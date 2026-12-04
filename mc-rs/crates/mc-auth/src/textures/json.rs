// Translated into Rust from Gson 2.2.4's `com.google.gson.stream.JsonReader`, and reduced to
// what the textures payload needs. Gson's notice, which its licence asks to keep:
//
// Copyright (C) 2010 Google Inc.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//      http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Gson 2.2.4's `JsonReader`, as `Gson.fromJson` drives it: lenient while the value is read,
//! then strict to check that nothing but whitespace follows.
//!
//! Lenient mode takes much more than JSON: `//`, `#` and `/* */` comments, single-quoted and
//! unquoted names and strings, `=` or `=>` after a name, `;` between members and elements, an
//! empty array element as null, keywords in any letter case, and a `)]}'` line before the
//! document. This keeps those rules and the exact places where the reader gives up. The text is
//! a Java string, UTF-16 code units, as Gson sees it.

/// Gson reads through a buffer of 1024 chars. A number token that fills it is read as an
/// unquoted string instead.
const BUFFER_SIZE: usize = 1024;

/// The kind of the next token (`JsonToken`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Token {
    BeginArray,
    EndArray,
    BeginObject,
    EndObject,
    Name,
    String,
    Number,
    Boolean,
    Null,
    EndDocument,
}

/// Why a read failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Error {
    /// `EOFException`: the text ended where something had to follow.
    Eof,
    /// `MalformedJsonException`, or the `IllegalStateException` for asking for another kind of
    /// token than the next one. Gson reports both as a `JsonSyntaxException`.
    Syntax,
    /// `NumberFormatException`: a `\u` escape with a non-hex digit, or a string `nextLong`
    /// cannot read as a `long`.
    NumberFormat,
}

/// The token the last peek found and nobody has consumed yet (`PEEKED_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Peeked {
    BeginObject,
    EndObject,
    BeginArray,
    EndArray,
    True,
    False,
    Null,
    SingleQuoted,
    DoubleQuoted,
    Unquoted,
    SingleQuotedName,
    DoubleQuotedName,
    UnquotedName,
    /// A number that fits a `long`, already consumed into `peeked_long`.
    Long,
    /// Any other number, `number_len` chars from `pos`.
    Number,
    Eof,
}

/// Where in the document the reader is (`JsonScope`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    EmptyArray,
    NonemptyArray,
    EmptyObject,
    DanglingName,
    NonemptyObject,
    EmptyDocument,
    NonemptyDocument,
}

/// A pull reader over one document.
pub(super) struct Reader<'a> {
    text: &'a [u16],
    pos: usize,
    lenient: bool,
    peeked: Option<Peeked>,
    peeked_long: i64,
    number_len: usize,
    stack: Vec<Scope>,
}

impl<'a> Reader<'a> {
    pub(super) fn new(text: &'a [u16]) -> Self {
        Self {
            text,
            // The first buffer fill drops one byte order mark at the very start.
            pos: usize::from(text.first() == Some(&0xFEFF)),
            lenient: false,
            peeked: None,
            peeked_long: 0,
            number_len: 0,
            stack: vec![Scope::EmptyDocument],
        }
    }

    pub(super) fn set_lenient(&mut self, lenient: bool) {
        self.lenient = lenient;
    }

    pub(super) fn peek(&mut self) -> Result<Token, Error> {
        Ok(match self.peeked()? {
            Peeked::BeginObject => Token::BeginObject,
            Peeked::EndObject => Token::EndObject,
            Peeked::BeginArray => Token::BeginArray,
            Peeked::EndArray => Token::EndArray,
            Peeked::SingleQuotedName | Peeked::DoubleQuotedName | Peeked::UnquotedName => {
                Token::Name
            }
            Peeked::True | Peeked::False => Token::Boolean,
            Peeked::Null => Token::Null,
            Peeked::SingleQuoted | Peeked::DoubleQuoted | Peeked::Unquoted => Token::String,
            Peeked::Long | Peeked::Number => Token::Number,
            Peeked::Eof => Token::EndDocument,
        })
    }

    pub(super) fn begin_array(&mut self) -> Result<(), Error> {
        self.consume(Peeked::BeginArray)?;
        self.stack.push(Scope::EmptyArray);
        Ok(())
    }

    pub(super) fn end_array(&mut self) -> Result<(), Error> {
        self.consume(Peeked::EndArray)?;
        self.stack.pop();
        Ok(())
    }

    pub(super) fn begin_object(&mut self) -> Result<(), Error> {
        self.consume(Peeked::BeginObject)?;
        self.stack.push(Scope::EmptyObject);
        Ok(())
    }

    pub(super) fn end_object(&mut self) -> Result<(), Error> {
        self.consume(Peeked::EndObject)?;
        self.stack.pop();
        Ok(())
    }

    pub(super) fn has_next(&mut self) -> Result<bool, Error> {
        let peeked = self.peeked()?;
        Ok(peeked != Peeked::EndObject && peeked != Peeked::EndArray)
    }

    pub(super) fn next_name(&mut self) -> Result<Vec<u16>, Error> {
        let name = match self.peeked()? {
            Peeked::UnquotedName => self.unquoted_value()?,
            Peeked::SingleQuotedName => self.quoted_value(b'\'')?,
            Peeked::DoubleQuotedName => self.quoted_value(b'"')?,
            _ => return Err(Error::Syntax),
        };
        self.peeked = None;
        Ok(name)
    }

    pub(super) fn next_string(&mut self) -> Result<Vec<u16>, Error> {
        let value = match self.peeked()? {
            Peeked::Unquoted => self.unquoted_value()?,
            Peeked::SingleQuoted => self.quoted_value(b'\'')?,
            Peeked::DoubleQuoted => self.quoted_value(b'"')?,
            // In `Long.toString` form: `-0` reads as "0".
            Peeked::Long => self.peeked_long.to_string().encode_utf16().collect(),
            Peeked::Number => self.take_number(),
            _ => return Err(Error::Syntax),
        };
        self.peeked = None;
        Ok(value)
    }

    pub(super) fn next_boolean(&mut self) -> Result<bool, Error> {
        let value = match self.peeked()? {
            Peeked::True => true,
            Peeked::False => false,
            _ => return Err(Error::Syntax),
        };
        self.peeked = None;
        Ok(value)
    }

    pub(super) fn next_null(&mut self) -> Result<(), Error> {
        self.consume(Peeked::Null)
    }

    /// `nextLong`, for its outcome only: a number token, or a quoted string that
    /// `Long.parseLong` reads or that `Double.parseDouble` reads as a value the cast to `long`
    /// keeps.
    pub(super) fn next_long(&mut self) -> Result<(), Error> {
        let text = match self.peeked()? {
            Peeked::Long => {
                self.peeked = None;
                return Ok(());
            }
            Peeked::Number => self.take_number(),
            quoted @ (Peeked::SingleQuoted | Peeked::DoubleQuoted) => {
                let quote = if quoted == Peeked::SingleQuoted {
                    b'\''
                } else {
                    b'"'
                };
                let text = self.quoted_value(quote)?;
                if super::number::java_long(&text) {
                    self.peeked = None;
                    return Ok(());
                }
                text
            }
            _ => return Err(Error::Syntax),
        };
        if !super::number::java_double_is_long(&text) {
            return Err(Error::NumberFormat);
        }
        self.peeked = None;
        Ok(())
    }

    /// Skip one value, however deeply nested (without recursion).
    pub(super) fn skip_value(&mut self) -> Result<(), Error> {
        let mut depth = 0_i64;
        loop {
            match self.peeked()? {
                Peeked::BeginArray => {
                    self.stack.push(Scope::EmptyArray);
                    depth += 1;
                }
                Peeked::BeginObject => {
                    self.stack.push(Scope::EmptyObject);
                    depth += 1;
                }
                Peeked::EndArray | Peeked::EndObject => {
                    self.stack.pop();
                    depth -= 1;
                }
                Peeked::Unquoted | Peeked::UnquotedName => {
                    self.unquoted_value()?;
                }
                Peeked::SingleQuoted | Peeked::SingleQuotedName => {
                    self.quoted_value(b'\'')?;
                }
                Peeked::DoubleQuoted | Peeked::DoubleQuotedName => {
                    self.quoted_value(b'"')?;
                }
                Peeked::Number => self.pos += self.number_len,
                // Already consumed by the peek.
                Peeked::True | Peeked::False | Peeked::Null | Peeked::Long | Peeked::Eof => {}
            }
            self.peeked = None;
            if depth == 0 {
                return Ok(());
            }
        }
    }

    /// Gson's map adapter reads an object's names as string values.
    pub(super) fn promote_name_to_value(&mut self) -> Result<(), Error> {
        let value = match self.peeked()? {
            Peeked::DoubleQuotedName => Peeked::DoubleQuoted,
            Peeked::SingleQuotedName => Peeked::SingleQuoted,
            Peeked::UnquotedName => Peeked::Unquoted,
            _ => return Err(Error::Syntax),
        };
        self.peeked = Some(value);
        Ok(())
    }

    fn peeked(&mut self) -> Result<Peeked, Error> {
        if let Some(peeked) = self.peeked {
            return Ok(peeked);
        }
        let peeked = self.do_peek()?;
        self.peeked = Some(peeked);
        Ok(peeked)
    }

    /// Consume the next token, which must be `expected`.
    fn consume(&mut self, expected: Peeked) -> Result<(), Error> {
        if self.peeked()? != expected {
            return Err(Error::Syntax);
        }
        self.peeked = None;
        Ok(())
    }

    fn set_scope(&mut self, scope: Scope) {
        if let Some(top) = self.stack.last_mut() {
            *top = scope;
        }
    }

    fn check_lenient(&self) -> Result<(), Error> {
        if self.lenient {
            Ok(())
        } else {
            Err(Error::Syntax)
        }
    }

    /// The code unit at `index`, as ASCII; every other code unit is 0x80, which no rule names.
    fn byte_at(&self, index: usize) -> Option<u8> {
        self.text
            .get(index)
            .map(|&c| u8::try_from(c).ok().filter(u8::is_ascii).unwrap_or(0x80))
    }

    fn do_peek(&mut self) -> Result<Peeked, Error> {
        let scope = *self.stack.last().ok_or(Error::Syntax)?;
        match scope {
            Scope::EmptyArray => self.set_scope(Scope::NonemptyArray),
            Scope::NonemptyArray => match self.next_non_whitespace_or_eof()? {
                b']' => return Ok(Peeked::EndArray),
                b';' => self.check_lenient()?,
                b',' => {}
                // "Unterminated array"
                _ => return Err(Error::Syntax),
            },
            Scope::EmptyObject | Scope::NonemptyObject => {
                self.set_scope(Scope::DanglingName);
                if scope == Scope::NonemptyObject {
                    match self.next_non_whitespace_or_eof()? {
                        b'}' => return Ok(Peeked::EndObject),
                        b';' => self.check_lenient()?,
                        b',' => {}
                        // "Unterminated object"
                        _ => return Err(Error::Syntax),
                    }
                }
                return match self.next_non_whitespace_or_eof()? {
                    b'"' => Ok(Peeked::DoubleQuotedName),
                    b'\'' => {
                        self.check_lenient()?;
                        Ok(Peeked::SingleQuotedName)
                    }
                    // A trailing comma: "Expected name".
                    b'}' if scope == Scope::NonemptyObject => Err(Error::Syntax),
                    b'}' => Ok(Peeked::EndObject),
                    c => {
                        self.check_lenient()?;
                        self.pos -= 1;
                        if self.is_literal(c)? {
                            Ok(Peeked::UnquotedName)
                        } else {
                            // "Expected name"
                            Err(Error::Syntax)
                        }
                    }
                };
            }
            Scope::DanglingName => {
                self.set_scope(Scope::NonemptyObject);
                match self.next_non_whitespace_or_eof()? {
                    b':' => {}
                    b'=' => {
                        self.check_lenient()?;
                        if self.byte_at(self.pos) == Some(b'>') {
                            self.pos += 1;
                        }
                    }
                    // "Expected ':'"
                    _ => return Err(Error::Syntax),
                }
            }
            Scope::EmptyDocument => {
                if self.lenient {
                    self.consume_non_execute_prefix()?;
                }
                self.set_scope(Scope::NonemptyDocument);
            }
            Scope::NonemptyDocument => {
                if self.next_non_whitespace()?.is_none() {
                    return Ok(Peeked::Eof);
                }
                self.check_lenient()?;
                self.pos -= 1;
            }
        }

        let c = self.next_non_whitespace_or_eof()?;
        match c {
            b']' if scope == Scope::EmptyArray => return Ok(Peeked::EndArray),
            // In an array, a missing element is null: `[1,]` and `[,1]`.
            b']' | b';' | b',' => {
                if !matches!(scope, Scope::EmptyArray | Scope::NonemptyArray) {
                    // "Unexpected value"
                    return Err(Error::Syntax);
                }
                self.check_lenient()?;
                self.pos -= 1;
                return Ok(Peeked::Null);
            }
            b'\'' => {
                self.check_lenient()?;
                return Ok(Peeked::SingleQuoted);
            }
            b'"' => {
                if self.stack.len() == 1 {
                    self.check_lenient()?;
                }
                return Ok(Peeked::DoubleQuoted);
            }
            b'[' => return Ok(Peeked::BeginArray),
            b'{' => return Ok(Peeked::BeginObject),
            _ => self.pos -= 1,
        }
        if self.stack.len() == 1 {
            // A top-level value that is not an object or array.
            self.check_lenient()?;
        }
        if let Some(keyword) = self.peek_keyword()? {
            return Ok(keyword);
        }
        if let Some(number) = self.peek_number()? {
            return Ok(number);
        }
        if !self.is_literal(c)? {
            // "Expected value"
            return Err(Error::Syntax);
        }
        self.check_lenient()?;
        Ok(Peeked::Unquoted)
    }

    /// `true`, `false` or `null`, each letter in either case, not followed by more of a literal.
    fn peek_keyword(&mut self) -> Result<Option<Peeked>, Error> {
        let (keyword, peeked) = match self.byte_at(self.pos) {
            Some(b't' | b'T') => ("true", Peeked::True),
            Some(b'f' | b'F') => ("false", Peeked::False),
            Some(b'n' | b'N') => ("null", Peeked::Null),
            _ => return Ok(None),
        };
        for (i, letter) in keyword.bytes().enumerate().skip(1) {
            if !self
                .byte_at(self.pos + i)
                .is_some_and(|c| c.eq_ignore_ascii_case(&letter))
            {
                return Ok(None);
            }
        }
        if let Some(next) = self.byte_at(self.pos + keyword.len()) {
            if self.is_literal(next)? {
                return Ok(None);
            }
        }
        self.pos += keyword.len();
        Ok(Some(peeked))
    }

    /// A JSON number that ends at a delimiter or the end of the text. A leading zero followed by
    /// a digit is not one (it could be octal), and neither is anything 1024 chars or longer.
    fn peek_number(&mut self) -> Result<Option<Peeked>, Error> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Last {
            None,
            Sign,
            Digit,
            Decimal,
            FractionDigit,
            ExpE,
            ExpSign,
            ExpDigit,
        }
        const MIN_INCOMPLETE_INTEGER: i64 = i64::MIN / 10;
        // Accumulated negatively, so that `i64::MIN` fits; Java's arithmetic wraps.
        let mut value = 0_i64;
        let mut negative = false;
        let mut fits_in_long = true;
        let mut last = Last::None;
        let mut i = 0;
        loop {
            if i == BUFFER_SIZE {
                return Ok(None);
            }
            let Some(c) = self.byte_at(self.pos + i) else {
                break;
            };
            match c {
                b'-' if last == Last::None => {
                    negative = true;
                    last = Last::Sign;
                }
                b'-' | b'+' if last == Last::ExpE => last = Last::ExpSign,
                b'e' | b'E' if matches!(last, Last::Digit | Last::FractionDigit) => {
                    last = Last::ExpE;
                }
                b'.' if last == Last::Digit => last = Last::Decimal,
                b'-' | b'+' | b'e' | b'E' | b'.' => return Ok(None),
                b'0'..=b'9' => {
                    let digit = i64::from(c - b'0');
                    match last {
                        Last::None | Last::Sign => {
                            value = -digit;
                            last = Last::Digit;
                        }
                        Last::Digit => {
                            if value == 0 {
                                return Ok(None);
                            }
                            let new_value = value.wrapping_mul(10).wrapping_sub(digit);
                            fits_in_long &= value > MIN_INCOMPLETE_INTEGER
                                || (value == MIN_INCOMPLETE_INTEGER && new_value < value);
                            value = new_value;
                        }
                        Last::Decimal => last = Last::FractionDigit,
                        Last::ExpE | Last::ExpSign => last = Last::ExpDigit,
                        Last::FractionDigit | Last::ExpDigit => {}
                    }
                }
                _ => {
                    if !self.is_literal(c)? {
                        break;
                    }
                    return Ok(None);
                }
            }
            i += 1;
        }
        if last == Last::Digit && fits_in_long && (value != i64::MIN || negative) {
            self.peeked_long = if negative {
                value
            } else {
                value.wrapping_neg()
            };
            self.pos += i;
            Ok(Some(Peeked::Long))
        } else if matches!(last, Last::Digit | Last::FractionDigit | Last::ExpDigit) {
            self.number_len = i;
            Ok(Some(Peeked::Number))
        } else {
            Ok(None)
        }
    }

    /// Whether `c` can be part of an unquoted literal. The delimiters that strict JSON does not
    /// have are errors outside lenient mode.
    fn is_literal(&self, c: u8) -> Result<bool, Error> {
        match c {
            b'/' | b'\\' | b';' | b'#' | b'=' => {
                self.check_lenient()?;
                Ok(false)
            }
            b'{' | b'}' | b'[' | b']' | b':' | b',' | b' ' | b'\t' | 0x0C | b'\r' | b'\n' => {
                Ok(false)
            }
            _ => Ok(true),
        }
    }

    fn take_number(&mut self) -> Vec<u16> {
        let number = self.text[self.pos..self.pos + self.number_len].to_vec();
        self.pos += self.number_len;
        number
    }

    /// The rest of a quoted string, up to the closing `quote`. Raw control characters and line
    /// breaks are kept.
    fn quoted_value(&mut self, quote: u8) -> Result<Vec<u16>, Error> {
        let mut value = Vec::new();
        loop {
            // "Unterminated string"
            let &c = self.text.get(self.pos).ok_or(Error::Syntax)?;
            self.pos += 1;
            if c == u16::from(quote) {
                return Ok(value);
            }
            value.push(if c == u16::from(b'\\') {
                self.escape()?
            } else {
                c
            });
        }
    }

    /// The character after a backslash. Besides `\uXXXX`, `\t`, `\b`, `\n`, `\r` and `\f`, any
    /// character stands for itself: `\'` is `'` and `\q` is `q`.
    fn escape(&mut self) -> Result<u16, Error> {
        // "Unterminated escape sequence"
        let &escaped = self.text.get(self.pos).ok_or(Error::Syntax)?;
        self.pos += 1;
        Ok(match self.byte_at(self.pos - 1) {
            Some(b'u') => {
                let digits = self.text.get(self.pos..self.pos + 4).ok_or(Error::Syntax)?;
                let mut unit = 0_u16;
                for &digit in digits {
                    let digit = char::from_u32(u32::from(digit))
                        .and_then(|digit| digit.to_digit(16))
                        .ok_or(Error::NumberFormat)?;
                    unit = unit << 4 | digit as u16;
                }
                self.pos += 4;
                unit
            }
            Some(b't') => 0x09,
            Some(b'b') => 0x08,
            Some(b'n') => 0x0A,
            Some(b'r') => 0x0D,
            Some(b'f') => 0x0C,
            _ => escaped,
        })
    }

    /// An unquoted name or string: everything up to the next delimiter.
    fn unquoted_value(&mut self) -> Result<Vec<u16>, Error> {
        let start = self.pos;
        while let Some(c) = self.byte_at(self.pos) {
            if !self.is_literal(c)? {
                break;
            }
            self.pos += 1;
        }
        Ok(self.text[start..self.pos].to_vec())
    }

    fn next_non_whitespace_or_eof(&mut self) -> Result<u8, Error> {
        self.next_non_whitespace()?.ok_or(Error::Eof)
    }

    /// The next character that is not whitespace or inside a comment, consumed; `None` at the
    /// end of the text. Only space, tab, CR and LF are whitespace.
    fn next_non_whitespace(&mut self) -> Result<Option<u8>, Error> {
        while let Some(c) = self.byte_at(self.pos) {
            self.pos += 1;
            match c {
                b'\n' | b' ' | b'\r' | b'\t' => {}
                b'/' => {
                    // A '/' that ends the text is returned as it is.
                    let Some(next) = self.byte_at(self.pos) else {
                        return Ok(Some(c));
                    };
                    self.check_lenient()?;
                    match next {
                        b'*' => {
                            // Up to the first "*/" after the "/*".
                            let start = self.pos + 1;
                            let end = self.text[start..]
                                .windows(2)
                                .position(|pair| pair == [u16::from(b'*'), u16::from(b'/')])
                                // "Unterminated comment"
                                .ok_or(Error::Syntax)?;
                            self.pos = start + end + 2;
                        }
                        b'/' => {
                            self.pos += 1;
                            self.skip_to_end_of_line();
                        }
                        _ => return Ok(Some(c)),
                    }
                }
                b'#' => {
                    self.check_lenient()?;
                    self.skip_to_end_of_line();
                }
                _ => return Ok(Some(c)),
            }
        }
        Ok(None)
    }

    /// A `//` or `#` comment ends after the first CR or LF.
    fn skip_to_end_of_line(&mut self) {
        while let Some(c) = self.byte_at(self.pos) {
            self.pos += 1;
            if c == b'\n' || c == b'\r' {
                break;
            }
        }
    }

    /// A `)]}'` line before the document, after any whitespace and comments.
    fn consume_non_execute_prefix(&mut self) -> Result<(), Error> {
        self.next_non_whitespace_or_eof()?;
        self.pos -= 1;
        let prefix = ")]}'\n".bytes().map(u16::from);
        if self.text[self.pos..].iter().copied().take(5).eq(prefix) {
            self.pos += 5;
        }
        Ok(())
    }
}
