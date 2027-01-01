//! JSON that a resource pack brings, read the way vanilla 1.8.9 reads it.
//!
//! Vanilla reads every JSON file in a pack with Gson 2.2.4 in lenient mode: `pack.mcmeta` (with
//! its `language` section), block models and blockstates, texture `.mcmeta` files,
//! `sounds.json`, and the post shader and program files. A pack whose files a strict JSON parser
//! refuses still lists and loads there, so [`parse`] and [`from_slice`] take the same text:
//!
//! * one byte order mark at the very start (Gson's `JsonReader` drops it on its first read);
//! * `//`, `#` and `/* */` comments, single-quoted and unquoted names and strings, `=` or `=>`
//!   after a name, `;` between members and elements, keywords in any letter case, and a `)]}'`
//!   line before the document;
//! * an empty array element, which is `null` (`[1,,2]`, and the one a trailing comma leaves);
//! * control characters inside a string, and a backslash before any other character, which then
//!   stands for itself;
//! * a document with nothing but whitespace and comments, which is `null`.
//!
//! It still refuses what Gson refuses: a second byte order mark, a separator right before `}`, an
//! unterminated string or comment, and anything but whitespace after the top-level value,
//! comments included, because Gson checks the end of the document with leniency off again. The
//! bytes are decoded as UTF-8 with each malformed sequence replaced, as Java's decoder does.
//!
//! Vanilla reads texture `.mcmeta` files and `sounds.json` in the platform charset, so there a
//! byte order mark is skipped only where that charset is UTF-8. Here it is skipped for every file.
//!
//! Strict JSON goes through serde's parser exactly as before; only text it refuses is read again
//! by the lenient reader, so a well-formed file reads the same as it always has.

use serde::de::DeserializeOwned;
use serde_json::{Map, Number, Value};

/// Containers nested deeper than this are refused, as serde's own parser refuses them. Gson has
/// no limit of its own (it fails once the Java stack runs out); no real pack nests this deep.
const MAX_DEPTH: usize = 128;

/// Gson reads through a buffer of 1024 chars. A number token that fills it is read as an unquoted
/// string instead.
const NUMBER_BUFFER: usize = 1024;

/// `Long.MIN_VALUE / 10`: Gson's bound for one more digit of a negative accumulator.
const MIN_INCOMPLETE_INTEGER: i64 = i64::MIN / 10;

/// Parses pack JSON into a tree.
///
/// Strict JSON is read by serde. Anything else is read as vanilla's Gson reads it (see the
/// module docs). When neither accepts the text, the strict parser's error is returned.
pub fn parse(bytes: &[u8]) -> Result<Value, serde_json::Error> {
    match serde_json::from_slice(bytes) {
        Ok(mut value) => {
            if bytes.windows(2).any(|pair| pair == b"-0") {
                read_minus_zero_as_zero(&mut value);
            }
            Ok(value)
        }
        Err(strict) => parse_lenient(bytes).map_err(|_| strict),
    }
}

/// Gson reads a whole number as a `long`, which has no negative zero; serde keeps the text `-0`.
fn read_minus_zero_as_zero(value: &mut Value) {
    match value {
        Value::Number(number) if number.as_str() == "-0" => *number = Number::from(0),
        Value::Array(items) => items.iter_mut().for_each(read_minus_zero_as_zero),
        Value::Object(members) => members.values_mut().for_each(read_minus_zero_as_zero),
        _ => {}
    }
}

/// Deserialises pack JSON into `T`.
///
/// Strict JSON goes straight to `T`. Text the strict parser refuses, and a strict document `T`
/// refuses (a repeated member, which Gson reads as the last one), is read as Gson reads it and
/// then given to `T`. The error is the strict one when the text was strict JSON or Gson refuses
/// it too, else what `T` makes of Gson's tree.
pub fn from_slice<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    let strict = match serde_json::from_slice(bytes) {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    match parse_lenient(bytes) {
        Ok(value) => {
            serde_json::from_value(value).map_err(
                |lenient| {
                    if strict.is_data() {
                        strict
                    } else {
                        lenient
                    }
                },
            )
        }
        Err(_) => Err(strict),
    }
}

/// Pack JSON that a strict parser refuses, written out again as strict JSON: what Gson reads in
/// it, with object names in sorted order and a repeated name once. For readers with a strict JSON
/// parser of their own; `None` when Gson refuses the text too.
#[must_use]
pub fn to_strict_json(bytes: &[u8]) -> Option<String> {
    parse_lenient(bytes).ok().map(|value| value.to_string())
}

/// Why the lenient reader refused a document: Gson's message, with the char offset.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Malformed {
    message: &'static str,
    at: usize,
}

/// vanilla 1.8.9's `JsonParser.parse(Reader)` over Gson 2.2.4: the value is read leniently, then
/// the rest of the document strictly.
fn parse_lenient(bytes: &[u8]) -> Result<Value, Malformed> {
    Reader::new(bytes).document()
}

/// Gson's `JsonReader.isLiteral`: whether `c` can be part of an unquoted name, string or number.
fn is_literal(c: char) -> bool {
    !matches!(
        c,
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
            | ' '
            | '\t'
            | '\u{c}'
            | '\r'
            | '\n'
    )
}

/// Where a number token is, as Gson's `peekNumber` tracks it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NumberPart {
    None,
    Sign,
    Digit,
    Decimal,
    FractionDigit,
    ExpE,
    ExpSign,
    ExpDigit,
}

struct Reader {
    chars: Vec<char>,
    pos: usize,
    depth: usize,
}

impl Reader {
    fn new(bytes: &[u8]) -> Self {
        let chars: Vec<char> = String::from_utf8_lossy(bytes).chars().collect();
        // Gson's first buffer fill drops one byte order mark at the very start.
        let pos = usize::from(chars.first() == Some(&'\u{feff}'));
        Self {
            chars,
            pos,
            depth: 0,
        }
    }

    fn error(&self, message: &'static str) -> Malformed {
        Malformed {
            message,
            at: self.pos,
        }
    }

    fn document(mut self) -> Result<Value, Malformed> {
        // `Streams.parse`: when the first token runs into the end of the text, the document is
        // empty and reads as JSON null.
        if self.next_non_whitespace()?.is_none() {
            return Ok(Value::Null);
        }
        self.pos -= 1;
        // `consumeNonExecutePrefix`.
        if self.chars[self.pos..].starts_with(&[')', ']', '}', '\'', '\n']) {
            self.pos += 5;
        }
        if self.next_non_whitespace()?.is_none() {
            return Ok(Value::Null);
        }
        self.pos -= 1;
        let value = self.value()?;
        // `JsonParser.parse` then peeks with leniency off again, unless the value is null: only
        // whitespace may follow (a comment there is malformed too).
        if !value.is_null()
            && !self.chars[self.pos..]
                .iter()
                .all(|c| matches!(c, ' ' | '\n' | '\r' | '\t'))
        {
            return Err(self.error("the document goes on after its value"));
        }
        Ok(value)
    }

    /// Gson's `nextNonWhitespace`, lenient: consumes and returns the next character that is not
    /// whitespace or inside a comment, or `None` at the end of the text.
    fn next_non_whitespace(&mut self) -> Result<Option<char>, Malformed> {
        while let Some(&c) = self.chars.get(self.pos) {
            self.pos += 1;
            match c {
                ' ' | '\n' | '\r' | '\t' => {}
                '/' => match self.chars.get(self.pos) {
                    Some('*') => {
                        self.pos += 1;
                        let end = self.chars[self.pos..]
                            .windows(2)
                            .position(|pair| pair == ['*', '/'])
                            .ok_or_else(|| self.error("unterminated comment"))?;
                        self.pos += end + 2;
                    }
                    Some('/') => {
                        self.pos += 1;
                        self.skip_to_end_of_line();
                    }
                    _ => return Ok(Some(c)),
                },
                '#' => self.skip_to_end_of_line(),
                _ => return Ok(Some(c)),
            }
        }
        Ok(None)
    }

    /// Consumes everything up to and including the next `\n` or `\r`.
    fn skip_to_end_of_line(&mut self) {
        while let Some(&c) = self.chars.get(self.pos) {
            self.pos += 1;
            if c == '\n' || c == '\r' {
                break;
            }
        }
    }

    fn next_significant(&mut self) -> Result<char, Malformed> {
        self.next_non_whitespace()?
            .ok_or_else(|| self.error("end of input"))
    }

    fn value(&mut self) -> Result<Value, Malformed> {
        match self.next_significant()? {
            quote @ ('"' | '\'') => self.quoted(quote).map(Value::String),
            '[' => self.nested(Self::array),
            '{' => self.nested(Self::object),
            // An array reads its empty elements itself; anywhere else these start no value.
            ']' | ',' | ';' => Err(self.error("unexpected value")),
            _ => {
                self.pos -= 1;
                self.literal()
            }
        }
    }

    fn nested(
        &mut self,
        read: fn(&mut Self) -> Result<Value, Malformed>,
    ) -> Result<Value, Malformed> {
        if self.depth >= MAX_DEPTH {
            return Err(self.error("nested too deeply"));
        }
        self.depth += 1;
        let value = read(self);
        self.depth -= 1;
        value
    }

    fn array(&mut self) -> Result<Value, Malformed> {
        let mut items = Vec::new();
        let mut first = true;
        loop {
            if !first {
                match self.next_significant()? {
                    ']' => return Ok(Value::Array(items)),
                    ',' | ';' => {}
                    _ => return Err(self.error("unterminated array")),
                }
            }
            match self.next_significant()? {
                ']' if first => return Ok(Value::Array(items)),
                // An empty element is null; the separator after it is read as usual.
                ']' | ',' | ';' => {
                    self.pos -= 1;
                    items.push(Value::Null);
                }
                _ => {
                    self.pos -= 1;
                    items.push(self.value()?);
                }
            }
            first = false;
        }
    }

    fn object(&mut self) -> Result<Value, Malformed> {
        let mut members = Map::new();
        let mut first = true;
        loop {
            if !first {
                match self.next_significant()? {
                    '}' => return Ok(Value::Object(members)),
                    ',' | ';' => {}
                    _ => return Err(self.error("unterminated object")),
                }
            }
            let name = match self.next_significant()? {
                quote @ ('"' | '\'') => self.quoted(quote)?,
                '}' if first => return Ok(Value::Object(members)),
                c if is_literal(c) => {
                    self.pos -= 1;
                    self.unquoted()
                }
                _ => return Err(self.error("expected a name")),
            };
            match self.next_significant()? {
                ':' => {}
                '=' => {
                    if self.chars.get(self.pos) == Some(&'>') {
                        self.pos += 1;
                    }
                }
                _ => return Err(self.error("expected ':'")),
            }
            // `JsonObject.add`: a repeated name keeps the last value.
            let value = self.value()?;
            members.insert(name, value);
            first = false;
        }
    }

    /// A value that is not quoted and not a container: a keyword, a number, or an unquoted
    /// string, tried in that order as Gson's `doPeek` does.
    fn literal(&mut self) -> Result<Value, Malformed> {
        if let Some(keyword) = self.keyword() {
            return Ok(keyword);
        }
        if let Some(number) = self.number() {
            return Ok(Value::Number(number));
        }
        if !self.chars.get(self.pos).copied().is_some_and(is_literal) {
            return Err(self.error("expected a value"));
        }
        Ok(Value::String(self.unquoted()))
    }

    /// Gson's `peekKeyword`: `true`, `false` or `null` in any letter case, not followed by a
    /// literal character (`trues` is an unquoted string).
    fn keyword(&mut self) -> Option<Value> {
        let (word, value) = match self.chars.get(self.pos)? {
            't' | 'T' => ("true", Value::Bool(true)),
            'f' | 'F' => ("false", Value::Bool(false)),
            'n' | 'N' => ("null", Value::Null),
            _ => return None,
        };
        let len = word.len();
        let candidate = self.chars.get(self.pos..self.pos + len)?;
        if !candidate
            .iter()
            .zip(word.chars())
            .all(|(c, expected)| c.to_ascii_lowercase() == expected)
        {
            return None;
        }
        if self
            .chars
            .get(self.pos + len)
            .is_some_and(|&next| is_literal(next))
        {
            return None;
        }
        self.pos += len;
        Some(value)
    }

    /// Gson's `peekNumber`: JSON's number grammar, ending at a non-literal character. A number
    /// that fits a `long` reads as that `long` (so `-0` is `0`); any other keeps its text.
    fn number(&mut self) -> Option<Number> {
        let start = self.pos;
        let mut last = NumberPart::None;
        let mut value: i64 = 0; // Negative, so `Long.MIN_VALUE` fits.
        let mut negative = false;
        let mut fits_in_long = true;
        let mut len = 0;
        loop {
            if len == NUMBER_BUFFER {
                return None;
            }
            let Some(&c) = self.chars.get(start + len) else {
                break;
            };
            match c {
                '-' if last == NumberPart::None => {
                    negative = true;
                    last = NumberPart::Sign;
                }
                '-' | '+' if last == NumberPart::ExpE => last = NumberPart::ExpSign,
                'e' | 'E' if matches!(last, NumberPart::Digit | NumberPart::FractionDigit) => {
                    last = NumberPart::ExpE;
                }
                '.' if last == NumberPart::Digit => last = NumberPart::Decimal,
                '0'..='9' => {
                    let digit = i64::from(c as u8 - b'0');
                    match last {
                        NumberPart::None | NumberPart::Sign => {
                            value = -digit;
                            last = NumberPart::Digit;
                        }
                        NumberPart::Digit => {
                            if value == 0 {
                                // A leading zero (it could be octal).
                                return None;
                            }
                            let next = value.wrapping_mul(10).wrapping_sub(digit);
                            fits_in_long &= value > MIN_INCOMPLETE_INTEGER
                                || (value == MIN_INCOMPLETE_INTEGER && next < value);
                            value = next;
                        }
                        NumberPart::Decimal => last = NumberPart::FractionDigit,
                        NumberPart::ExpE | NumberPart::ExpSign => last = NumberPart::ExpDigit,
                        NumberPart::FractionDigit | NumberPart::ExpDigit => {}
                    }
                }
                _ if is_literal(c) => return None,
                _ => break,
            }
            len += 1;
        }
        if last == NumberPart::Digit && fits_in_long && (value != i64::MIN || negative) {
            self.pos = start + len;
            return Some(Number::from(if negative { value } else { -value }));
        }
        if matches!(
            last,
            NumberPart::Digit | NumberPart::FractionDigit | NumberPart::ExpDigit
        ) {
            let text: String = self.chars[start..start + len].iter().collect();
            // JSON's own number grammar, so serde keeps the text as it is.
            let number = text.parse::<Number>().ok()?;
            self.pos = start + len;
            return Some(number);
        }
        None
    }

    /// Gson's `nextUnquotedValue`: literal characters up to the first that is not.
    fn unquoted(&mut self) -> String {
        let start = self.pos;
        while self.chars.get(self.pos).copied().is_some_and(is_literal) {
            self.pos += 1;
        }
        self.chars[start..self.pos].iter().collect()
    }

    /// Gson's `nextQuotedValue`, after the opening quote: everything up to the same quote,
    /// with escapes resolved. Java strings are UTF-16, so `\u` escapes are code units: a pair
    /// makes one character and a lone surrogate becomes U+FFFD.
    fn quoted(&mut self, quote: char) -> Result<String, Malformed> {
        let mut units: Vec<u16> = Vec::new();
        let mut buffer = [0u16; 2];
        loop {
            let Some(&c) = self.chars.get(self.pos) else {
                return Err(self.error("unterminated string"));
            };
            self.pos += 1;
            if c == quote {
                return Ok(String::from_utf16_lossy(&units));
            }
            if c != '\\' {
                units.extend_from_slice(c.encode_utf16(&mut buffer));
                continue;
            }
            let Some(&escaped) = self.chars.get(self.pos) else {
                return Err(self.error("unterminated escape sequence"));
            };
            self.pos += 1;
            let unescaped = match escaped {
                'u' => {
                    let digits = self
                        .chars
                        .get(self.pos..self.pos + 4)
                        .ok_or_else(|| self.error("unterminated escape sequence"))?;
                    let mut unit: u16 = 0;
                    for digit in digits {
                        let digit = digit
                            .to_digit(16)
                            .ok_or_else(|| self.error("malformed \\u escape"))?;
                        unit = (unit << 4) | digit as u16;
                    }
                    self.pos += 4;
                    units.push(unit);
                    continue;
                }
                't' => '\t',
                'b' => '\u{8}',
                'n' => '\n',
                'r' => '\r',
                'f' => '\u{c}',
                // `'`, `"`, `\`, and every other character stand for themselves.
                other => other,
            };
            units.extend_from_slice(unescaped.encode_utf16(&mut buffer));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lenient(text: &str) -> Result<Value, Malformed> {
        parse_lenient(text.as_bytes())
    }

    fn accepts(text: &str) -> Value {
        lenient(text).unwrap_or_else(|error| panic!("Gson reads {text:?}, got {error:?}"))
    }

    fn rejects(text: &str) {
        assert!(
            lenient(text).is_err(),
            "Gson refuses {text:?}, got {:?}",
            lenient(text)
        );
    }

    /// The shape of a pack.mcmeta saved by a Windows editor: a UTF-8 byte order mark, CRLF line
    /// ends, and a raw section sign in the description.
    const BOM_MCMETA: &[u8] = b"\xEF\xBB\xBF{\r\n  \"pack\": {\r\n    \"pack_format\": 1,\r\n    \"description\": \"\xC2\xA77best\"\r\n  }\r\n}\r\n";

    #[test]
    fn a_byte_order_mark_crlf_and_a_raw_section_sign_read_as_gson_reads_them() {
        assert!(serde_json::from_slice::<Value>(BOM_MCMETA).is_err());
        let value = parse(BOM_MCMETA).expect("Gson skips one byte order mark");
        assert_eq!(
            value,
            serde_json::json!({"pack": {"pack_format": 1, "description": "\u{a7}7best"}})
        );
        let mut two = b"\xEF\xBB\xBF".to_vec();
        two.extend_from_slice(BOM_MCMETA);
        assert!(
            parse(&two).is_err(),
            "only the first byte order mark is skipped"
        );
    }

    #[test]
    fn strict_json_reads_as_serde_reads_it() {
        for text in [
            r#"{"a":[1,2.5,-3e2,"xé\n",true,false,null],"b":{}}"#,
            "[]",
            "\"top\"",
            "12345678901234567890123",
            "-0.0",
        ] {
            let strict: Value = serde_json::from_str(text).unwrap();
            assert_eq!(parse(text.as_bytes()).unwrap(), strict, "{text}");
        }
    }

    #[test]
    fn comments_quotes_and_separators_follow_gson() {
        assert_eq!(
            accepts(
                "// made by hand\n{pack: {'pack_format': 1, description: 'Hand made'} # done\n}"
            ),
            serde_json::json!({"pack": {"pack_format": 1, "description": "Hand made"}})
        );
        assert_eq!(accepts("/* c */ {\"a\":1}"), serde_json::json!({"a": 1}));
        assert_eq!(
            accepts("{\"a\"=1;\"b\"=>2,c:3}"),
            serde_json::json!({"a": 1, "b": 2, "c": 3})
        );
        assert_eq!(
            accepts("{\"a\":TRUE,\"b\":Null,\"c\":fAlSe}"),
            serde_json::json!({"a": true, "b": null, "c": false})
        );
        assert_eq!(
            accepts("{\"a\":trues,\"b\":nullsoft}"),
            serde_json::json!({"a": "trues", "b": "nullsoft"})
        );
        assert_eq!(accepts(")]}'\n{\"a\":1}"), serde_json::json!({"a": 1}));
        assert_eq!(
            accepts("{'q':'say \"hi\"', \"r\":\"it's\"}"),
            serde_json::json!({"q": "say \"hi\"", "r": "it's"})
        );
    }

    #[test]
    fn empty_array_elements_are_null_and_a_separator_before_a_close_brace_is_refused() {
        assert_eq!(accepts("[1,2,]"), serde_json::json!([1, 2, null]));
        assert_eq!(accepts("[1,,2]"), serde_json::json!([1, null, 2]));
        assert_eq!(accepts("[,]"), serde_json::json!([null, null]));
        assert_eq!(accepts("[1;2]"), serde_json::json!([1, 2]));
        rejects("{\"a\":1,}");
        rejects("{,}");
        rejects("[1 2]");
        rejects("{\"a\" 1}");
    }

    #[test]
    fn strings_take_control_characters_and_resolve_every_escape() {
        assert_eq!(
            accepts("{\"a\":\"line1\nline2\ttab\"}"),
            serde_json::json!({"a": "line1\nline2\ttab"})
        );
        assert_eq!(
            accepts(r#"["\q\/\'\"\\", "😀", "\ud800x", "§"]"#),
            serde_json::json!(["q/'\"\\", "\u{1f600}", "\u{fffd}x", "\u{a7}"])
        );
        rejects(r#"["\u12G4"]"#);
        rejects(r#"["\u12"]"#);
        rejects("[\"open");
        rejects("['open");
    }

    #[test]
    fn numbers_follow_peek_number() {
        let number = |text: &str| accepts(&format!("[{text}]"))[0].clone();
        assert_eq!(number("-0"), serde_json::json!(0));
        let strict = parse(br#"{"a":[-0,-0.0,-1],"b":{"c":-0}}"#).expect("strict JSON");
        assert_eq!(strict.to_string(), r#"{"a":[0,-0.0,-1],"b":{"c":0}}"#);
        assert_eq!(number("10"), serde_json::json!(10));
        assert_eq!(number("1.0000001").to_string(), "1.0000001");
        // serde writes an exponent's `E` as `e`; the value is the same.
        assert_eq!(number("1E+5").to_string(), "1e+5");
        assert_eq!(
            number("9223372036854775808").to_string(),
            "9223372036854775808"
        );
        assert_eq!(number("-9223372036854775808"), serde_json::json!(i64::MIN));
        // Not JSON numbers, so unquoted strings.
        for text in [
            "01", "-01", "1.", ".5", "+1", "1e", "-", "0x10", "12abc", "NaN",
        ] {
            assert_eq!(number(text), Value::String(text.to_owned()), "{text}");
        }
        let long = "1".repeat(NUMBER_BUFFER);
        assert_eq!(number(&long), Value::String(long.clone()));
        let shorter = "1".repeat(NUMBER_BUFFER - 1);
        assert!(number(&shorter).is_number());
    }

    #[test]
    fn the_end_of_the_document_is_checked_strictly() {
        rejects("{\"a\":1} // done");
        rejects("{\"a\":1} /* never closed");
        rejects("{\"a\":1} x");
        rejects("not json");
        rejects("{ nope");
        assert_eq!(accepts("{\"a\":1} \r\n\t "), serde_json::json!({"a": 1}));
        // `JsonParser.parse` skips the check after a null value, and an empty document is null.
        assert_eq!(accepts("null garbage"), Value::Null);
        assert_eq!(accepts(""), Value::Null);
        assert_eq!(accepts("  /* only */ # a comment\n"), Value::Null);
        assert_eq!(accepts("nonsense"), Value::String("nonsense".to_owned()));
        rejects("/* never closed");
    }

    #[test]
    fn deep_nesting_is_refused_instead_of_overflowing_the_stack() {
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        assert!(lenient(&deep).is_err());
        let fine = format!("{}{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert!(lenient(&fine).is_ok());
    }

    #[test]
    fn lenient_text_is_written_out_as_strict_json() {
        assert_eq!(
            to_strict_json(b"\xEF\xBB\xBF{b: 'x', a: [1,] # c\n}").as_deref(),
            Some(r#"{"a":[1,null],"b":"x"}"#)
        );
        assert_eq!(to_strict_json(b"{\"a\":1,}"), None);
    }

    #[derive(serde::Deserialize, Debug)]
    struct Pair {
        a: i32,
    }

    #[test]
    fn from_slice_reads_lenient_text_and_keeps_the_last_of_a_repeated_member() {
        let pair: Pair = from_slice(b"\xEF\xBB\xBF{a: 1} ").unwrap();
        assert_eq!(pair.a, 1);
        assert!(serde_json::from_slice::<Pair>(br#"{"a":1,"a":2}"#).is_err());
        let pair: Pair = from_slice(br#"{"a":1,"a":2}"#).unwrap();
        assert_eq!(pair.a, 2, "JsonObject.add keeps the last value");
    }

    #[test]
    fn from_slice_keeps_the_strict_error_where_it_says_more() {
        // Strict JSON that `T` refuses: the positioned strict error.
        let error = from_slice::<Pair>(br#"{"a":"x"}"#).unwrap_err();
        assert!(error.line() > 0, "{error}");
        // Text neither reader takes: the strict error.
        let error = from_slice::<Pair>(b"{\"a\":1,}").unwrap_err();
        assert!(error.is_syntax(), "{error}");
        // Lenient text `T` refuses: what `T` makes of it.
        let error = from_slice::<Pair>(b"{a: 'x'}").unwrap_err();
        assert!(error.is_data(), "{error}");
    }
}
