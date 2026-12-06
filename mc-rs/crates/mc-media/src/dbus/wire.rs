//! The D-Bus wire format, after the D-Bus Specification's message protocol: values, signatures and
//! whole messages.
//!
//! Decoding takes both byte orders (a bus hands a peer's message on in the order the peer wrote it)
//! and every type a value can have, because a player's metadata may hold anything. It never panics
//! on bad input and bounds its work: the nesting depth, the array sizes and the number of values in
//! one message. Encoding writes little-endian, which every bus accepts.

use std::fmt;

/// Header flag: the sender wants no reply.
pub(crate) const NO_REPLY_EXPECTED: u8 = 0x1;

/// Header flag: the bus must not start a program to deliver this message.
pub(crate) const NO_AUTO_START: u8 = 0x2;

/// The largest message read; larger ones are skipped unread. The protocol allows 128 MiB, but an
/// MPRIS reply is a few kilobytes.
pub(crate) const MAX_MESSAGE: usize = 8 << 20;

/// The protocol's limit on one array's data.
const MAX_ARRAY: usize = 64 << 20;

/// The protocol's limit on nested containers (arrays, structs, dictionary entries and variants).
const MAX_DEPTH: u32 = 64;

/// The protocol's limits on nesting inside one signature.
const MAX_SIGNATURE_ARRAYS: u32 = 32;
const MAX_SIGNATURE_STRUCTS: u32 = 32;

/// At most this many values are decoded from one message: a bound on the memory a hostile or
/// broken peer can make a small message cost.
const VALUE_BUDGET: usize = 100_000;

// Header field codes.
const FIELD_PATH: u8 = 1;
const FIELD_INTERFACE: u8 = 2;
const FIELD_MEMBER: u8 = 3;
const FIELD_ERROR_NAME: u8 = 4;
const FIELD_REPLY_SERIAL: u8 = 5;
const FIELD_DESTINATION: u8 = 6;
const FIELD_SENDER: u8 = 7;
const FIELD_SIGNATURE: u8 = 8;

/// Why bytes could not be read as a message or a value could not be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WireError {
    /// The data ends before the value does.
    Truncated,
    /// The data contradicts itself (a bad length, missing terminator, unknown byte order...).
    Malformed,
    /// A signature that is not valid, or a value that does not match its signature.
    Signature,
    /// Nested deeper, or larger, than the protocol allows.
    TooLarge,
    /// More values than this client decodes from one message.
    TooComplex,
    /// A message type this client does not know (receivers must ignore those).
    UnknownKind,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            WireError::Truncated => "the message ends early",
            WireError::Malformed => "the message is malformed",
            WireError::Signature => "a type signature is invalid",
            WireError::TooLarge => "the message nests or grows beyond the protocol's limits",
            WireError::TooComplex => "the message holds too many values",
            WireError::UnknownKind => "the message type is unknown",
        })
    }
}

type Result<T> = std::result::Result<T, WireError>;

/// A D-Bus value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Byte(u8),
    Bool(bool),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    Double(f64),
    Str(String),
    ObjectPath(String),
    Signature(String),
    /// An index into the file descriptors sent with the message (never requested here).
    UnixFd(u32),
    /// An array of bytes (`ay`), kept as bytes.
    Bytes(Vec<u8>),
    /// Any other array: the element signature (so an empty array still has a type) and the
    /// elements. A dictionary is an array of [`Value::DictEntry`].
    Array(String, Vec<Value>),
    Struct(Vec<Value>),
    /// A dictionary entry; only valid as an array element.
    DictEntry(Box<Value>, Box<Value>),
    Variant(Box<Value>),
}

impl Value {
    /// This value's type signature.
    pub(crate) fn signature(&self) -> String {
        let mut signature = String::new();
        self.write_signature(&mut signature);
        signature
    }

    fn write_signature(&self, out: &mut String) {
        match self {
            Value::Byte(_) => out.push('y'),
            Value::Bool(_) => out.push('b'),
            Value::I16(_) => out.push('n'),
            Value::U16(_) => out.push('q'),
            Value::I32(_) => out.push('i'),
            Value::U32(_) => out.push('u'),
            Value::I64(_) => out.push('x'),
            Value::U64(_) => out.push('t'),
            Value::Double(_) => out.push('d'),
            Value::Str(_) => out.push('s'),
            Value::ObjectPath(_) => out.push('o'),
            Value::Signature(_) => out.push('g'),
            Value::UnixFd(_) => out.push('h'),
            Value::Bytes(_) => out.push_str("ay"),
            Value::Array(element, _) => {
                out.push('a');
                out.push_str(element);
            }
            Value::Struct(fields) => {
                out.push('(');
                for field in fields {
                    field.write_signature(out);
                }
                out.push(')');
            }
            Value::DictEntry(key, value) => {
                out.push('{');
                key.write_signature(out);
                value.write_signature(out);
                out.push('}');
            }
            Value::Variant(_) => out.push('v'),
        }
    }

    /// The value inside any number of variants.
    pub(crate) fn unwrapped(&self) -> &Value {
        let mut value = self;
        while let Value::Variant(inner) = value {
            value = inner;
        }
        value
    }

    /// A string or object path (inside variants too).
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self.unwrapped() {
            Value::Str(text) | Value::ObjectPath(text) => Some(text),
            _ => None,
        }
    }

    /// A boolean (inside variants too).
    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self.unwrapped() {
            Value::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// Any integer, or a whole, in-range double, as an `i128` (inside variants too). Players
    /// disagree on the integer types of some MPRIS values.
    pub(crate) fn as_integer(&self) -> Option<i128> {
        Some(match self.unwrapped() {
            Value::Byte(value) => i128::from(*value),
            Value::I16(value) => i128::from(*value),
            Value::U16(value) => i128::from(*value),
            Value::I32(value) => i128::from(*value),
            Value::U32(value) => i128::from(*value),
            Value::I64(value) => i128::from(*value),
            Value::U64(value) => i128::from(*value),
            Value::Double(value) if value.is_finite() && value.abs() < 9.0e18 => {
                // In range by the guard, so the cast is exact up to the fraction dropped.
                *value as i128
            }
            _ => return None,
        })
    }

    /// A double, or any integer as a double (inside variants too).
    pub(crate) fn as_f64(&self) -> Option<f64> {
        match self.unwrapped() {
            Value::Double(value) => Some(*value),
            other => other.as_integer().map(|value| value as f64),
        }
    }

    /// The elements of an array (inside variants too).
    pub(crate) fn as_array(&self) -> Option<&[Value]> {
        match self.unwrapped() {
            Value::Array(_, items) => Some(items),
            _ => None,
        }
    }

    /// The entries of a dictionary with string keys (inside variants too), in order.
    pub(crate) fn dict_entries(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.as_array()
            .unwrap_or(&[])
            .iter()
            .filter_map(|entry| match entry {
                Value::DictEntry(key, value) => Some((key.as_str()?, value.as_ref())),
                _ => None,
            })
    }

    /// The value under `key` in a dictionary with string keys.
    pub(crate) fn dict_get(&self, key: &str) -> Option<&Value> {
        self.dict_entries()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value)
    }
}

fn is_basic(code: u8) -> bool {
    matches!(
        code,
        b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b'h' | b's' | b'o' | b'g'
    )
}

fn alignment(code: u8) -> usize {
    match code {
        b'n' | b'q' => 2,
        b'b' | b'i' | b'u' | b'h' | b's' | b'o' | b'a' => 4,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        // y, g, v
        _ => 1,
    }
}

/// The length of the single complete type that `signature` starts with.
fn complete_type_len(signature: &[u8]) -> Result<usize> {
    fn end_of(signature: &[u8], at: usize, arrays: u32, structs: u32) -> Result<usize> {
        let code = *signature.get(at).ok_or(WireError::Signature)?;
        match code {
            b'v' => Ok(at + 1),
            code if is_basic(code) => Ok(at + 1),
            b'a' => {
                if arrays >= MAX_SIGNATURE_ARRAYS {
                    return Err(WireError::TooLarge);
                }
                if signature.get(at + 1) != Some(&b'{') {
                    return end_of(signature, at + 1, arrays + 1, structs);
                }
                // A dictionary entry: a basic key, one value, the closing brace.
                if structs >= MAX_SIGNATURE_STRUCTS {
                    return Err(WireError::TooLarge);
                }
                let key = *signature.get(at + 2).ok_or(WireError::Signature)?;
                if !is_basic(key) {
                    return Err(WireError::Signature);
                }
                let end = end_of(signature, at + 3, arrays + 1, structs + 1)?;
                if signature.get(end) != Some(&b'}') {
                    return Err(WireError::Signature);
                }
                Ok(end + 1)
            }
            b'(' => {
                if structs >= MAX_SIGNATURE_STRUCTS {
                    return Err(WireError::TooLarge);
                }
                let mut next = at + 1;
                if signature.get(next) == Some(&b')') {
                    // Empty structs are not allowed.
                    return Err(WireError::Signature);
                }
                loop {
                    match signature.get(next) {
                        Some(b')') => return Ok(next + 1),
                        Some(_) => next = end_of(signature, next, arrays, structs + 1)?,
                        None => return Err(WireError::Signature),
                    }
                }
            }
            _ => Err(WireError::Signature),
        }
    }
    end_of(signature, 0, 0, 0)
}

/// The complete types a (body) signature is made of.
fn split_signature(signature: &[u8]) -> Result<Vec<&[u8]>> {
    if signature.len() > 255 {
        return Err(WireError::Signature);
    }
    let mut types = Vec::new();
    let mut rest = signature;
    while !rest.is_empty() {
        let length = complete_type_len(rest)?;
        types.push(&rest[..length]);
        rest = &rest[length..];
    }
    Ok(types)
}

/// Reads values from a message, aligned to the message's start.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    big_endian: bool,
    budget: usize,
}

impl<'a> Reader<'a> {
    fn align(&mut self, alignment: usize) -> Result<()> {
        let padded = self.at.next_multiple_of(alignment);
        if padded > self.bytes.len() {
            return Err(WireError::Truncated);
        }
        self.at = padded;
        Ok(())
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(length).ok_or(WireError::Truncated)?;
        let bytes = self.bytes.get(self.at..end).ok_or(WireError::Truncated)?;
        self.at = end;
        Ok(bytes)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let bytes = self.take(N)?;
        <[u8; N]>::try_from(bytes).map_err(|_| WireError::Truncated)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        let bytes = self.array()?;
        Ok(if self.big_endian {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        })
    }

    fn u32(&mut self) -> Result<u32> {
        let bytes = self.array()?;
        Ok(if self.big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        })
    }

    fn u64(&mut self) -> Result<u64> {
        let bytes = self.array()?;
        Ok(if self.big_endian {
            u64::from_be_bytes(bytes)
        } else {
            u64::from_le_bytes(bytes)
        })
    }

    /// A string or object path: its length, its bytes, a nul.
    fn string(&mut self) -> Result<String> {
        let length = usize::try_from(self.u32()?).map_err(|_| WireError::TooLarge)?;
        let text = self.take(length)?;
        if self.u8()? != 0 {
            return Err(WireError::Malformed);
        }
        Ok(String::from_utf8_lossy(text).into_owned())
    }

    /// A signature: a one-byte length, its bytes, a nul.
    fn signature(&mut self) -> Result<&'a [u8]> {
        let length = usize::from(self.u8()?);
        let text = self.take(length)?;
        if self.u8()? != 0 {
            return Err(WireError::Malformed);
        }
        Ok(text)
    }

    /// One value of `signature`, which is exactly one complete type.
    fn value(&mut self, signature: &[u8], depth: u32) -> Result<Value> {
        self.budget = self.budget.checked_sub(1).ok_or(WireError::TooComplex)?;
        let code = *signature.first().ok_or(WireError::Signature)?;
        self.align(alignment(code))?;
        Ok(match code {
            b'y' => Value::Byte(self.u8()?),
            b'b' => Value::Bool(self.u32()? != 0),
            // Signed integers are the same bits read as two's complement.
            b'n' => Value::I16(self.u16()? as i16),
            b'q' => Value::U16(self.u16()?),
            b'i' => Value::I32(self.u32()? as i32),
            b'u' => Value::U32(self.u32()?),
            b'h' => Value::UnixFd(self.u32()?),
            b'x' => Value::I64(self.u64()? as i64),
            b't' => Value::U64(self.u64()?),
            b'd' => Value::Double(f64::from_bits(self.u64()?)),
            b's' => Value::Str(self.string()?),
            b'o' => Value::ObjectPath(self.string()?),
            b'g' => Value::Signature(String::from_utf8_lossy(self.signature()?).into_owned()),
            b'v' => {
                if depth >= MAX_DEPTH {
                    return Err(WireError::TooLarge);
                }
                let inner = self.signature()?;
                if inner.is_empty() || complete_type_len(inner)? != inner.len() {
                    return Err(WireError::Signature);
                }
                Value::Variant(Box::new(self.value(inner, depth + 1)?))
            }
            b'a' => {
                if depth >= MAX_DEPTH {
                    return Err(WireError::TooLarge);
                }
                let element = signature.get(1..).ok_or(WireError::Signature)?;
                let first = *element.first().ok_or(WireError::Signature)?;
                let length = usize::try_from(self.u32()?).map_err(|_| WireError::TooLarge)?;
                if length > MAX_ARRAY {
                    return Err(WireError::TooLarge);
                }
                // The padding to the first element is there even when the array is empty.
                self.align(alignment(first))?;
                if element == b"y" {
                    return Ok(Value::Bytes(self.take(length)?.to_vec()));
                }
                let end = self.at.checked_add(length).ok_or(WireError::Truncated)?;
                if end > self.bytes.len() {
                    return Err(WireError::Truncated);
                }
                let mut items = Vec::new();
                while self.at < end {
                    items.push(self.value(element, depth + 1)?);
                }
                if self.at != end {
                    return Err(WireError::Malformed);
                }
                Value::Array(String::from_utf8_lossy(element).into_owned(), items)
            }
            b'(' => {
                if depth >= MAX_DEPTH {
                    return Err(WireError::TooLarge);
                }
                let mut fields = Vec::new();
                let mut at = 1;
                while signature.get(at).is_some_and(|&code| code != b')') {
                    let rest = signature.get(at..).ok_or(WireError::Signature)?;
                    let length = complete_type_len(rest)?;
                    fields.push(self.value(&rest[..length], depth + 1)?);
                    at += length;
                }
                Value::Struct(fields)
            }
            b'{' => {
                if depth >= MAX_DEPTH {
                    return Err(WireError::TooLarge);
                }
                let key_type = signature.get(1..2).ok_or(WireError::Signature)?;
                let key = self.value(key_type, depth + 1)?;
                let rest = signature.get(2..).ok_or(WireError::Signature)?;
                let length = complete_type_len(rest)?;
                let value = self.value(&rest[..length], depth + 1)?;
                Value::DictEntry(Box::new(key), Box::new(value))
            }
            _ => return Err(WireError::Signature),
        })
    }
}

/// Writes values little-endian, aligned to the start of the buffer.
#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    fn pad(&mut self, alignment: usize) {
        let padded = self.bytes.len().next_multiple_of(alignment);
        self.bytes.resize(padded, 0);
    }

    fn u32(&mut self, value: u32) {
        self.pad(4);
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn string(&mut self, text: &str) -> Result<()> {
        if text.contains('\0') {
            return Err(WireError::Malformed);
        }
        let length = u32::try_from(text.len()).map_err(|_| WireError::TooLarge)?;
        self.u32(length);
        self.bytes.extend_from_slice(text.as_bytes());
        self.bytes.push(0);
        Ok(())
    }

    fn signature(&mut self, text: &str) -> Result<()> {
        let length = u8::try_from(text.len()).map_err(|_| WireError::Signature)?;
        if text.contains('\0') {
            return Err(WireError::Signature);
        }
        self.bytes.push(length);
        self.bytes.extend_from_slice(text.as_bytes());
        self.bytes.push(0);
        Ok(())
    }

    fn value(&mut self, value: &Value) -> Result<()> {
        match value {
            Value::Byte(byte) => self.bytes.push(*byte),
            Value::Bool(value) => self.u32(u32::from(*value)),
            Value::I16(value) => {
                self.pad(2);
                self.bytes.extend_from_slice(&value.to_le_bytes());
            }
            Value::U16(value) => {
                self.pad(2);
                self.bytes.extend_from_slice(&value.to_le_bytes());
            }
            Value::I32(value) => {
                self.pad(4);
                self.bytes.extend_from_slice(&value.to_le_bytes());
            }
            Value::U32(value) | Value::UnixFd(value) => self.u32(*value),
            Value::I64(value) => {
                self.pad(8);
                self.bytes.extend_from_slice(&value.to_le_bytes());
            }
            Value::U64(value) => {
                self.pad(8);
                self.bytes.extend_from_slice(&value.to_le_bytes());
            }
            Value::Double(value) => {
                self.pad(8);
                self.bytes.extend_from_slice(&value.to_bits().to_le_bytes());
            }
            Value::Str(text) | Value::ObjectPath(text) => self.string(text)?,
            Value::Signature(text) => self.signature(text)?,
            Value::Bytes(bytes) => {
                let length = u32::try_from(bytes.len()).map_err(|_| WireError::TooLarge)?;
                self.u32(length);
                self.bytes.extend_from_slice(bytes);
            }
            Value::Array(element, items) => {
                // Checked as the array type: a dictionary entry is valid only after `a`.
                let array = format!("a{element}");
                if complete_type_len(array.as_bytes())? != array.len() {
                    return Err(WireError::Signature);
                }
                self.u32(0);
                let length_at = self.bytes.len() - 4;
                self.pad(alignment(element.as_bytes()[0]));
                let start = self.bytes.len();
                for item in items {
                    if item.signature() != *element {
                        return Err(WireError::Signature);
                    }
                    self.value(item)?;
                }
                let length =
                    u32::try_from(self.bytes.len() - start).map_err(|_| WireError::TooLarge)?;
                self.bytes[length_at..length_at + 4].copy_from_slice(&length.to_le_bytes());
            }
            Value::Struct(fields) => {
                if fields.is_empty() {
                    return Err(WireError::Signature);
                }
                self.pad(8);
                for field in fields {
                    self.value(field)?;
                }
            }
            Value::DictEntry(key, value) => {
                if !key.signature().bytes().all(is_basic) {
                    return Err(WireError::Signature);
                }
                self.pad(8);
                self.value(key)?;
                self.value(value)?;
            }
            Value::Variant(inner) => {
                self.signature(&inner.signature())?;
                self.value(inner)?;
            }
        }
        Ok(())
    }
}

/// A message's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    MethodCall,
    MethodReturn,
    Error,
    Signal,
}

impl Kind {
    fn code(self) -> u8 {
        match self {
            Kind::MethodCall => 1,
            Kind::MethodReturn => 2,
            Kind::Error => 3,
            Kind::Signal => 4,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            1 => Kind::MethodCall,
            2 => Kind::MethodReturn,
            3 => Kind::Error,
            4 => Kind::Signal,
            _ => return None,
        })
    }
}

/// A whole message: its header fields and its body.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Message {
    pub(crate) kind: Kind,
    pub(crate) flags: u8,
    /// Set by the connection when it sends the message; never 0 on the wire.
    pub(crate) serial: u32,
    pub(crate) path: Option<String>,
    pub(crate) interface: Option<String>,
    pub(crate) member: Option<String>,
    pub(crate) error_name: Option<String>,
    pub(crate) reply_serial: Option<u32>,
    pub(crate) destination: Option<String>,
    pub(crate) sender: Option<String>,
    pub(crate) body: Vec<Value>,
}

impl Message {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            flags: 0,
            serial: 0,
            path: None,
            interface: None,
            member: None,
            error_name: None,
            reply_serial: None,
            destination: None,
            sender: None,
            body: Vec::new(),
        }
    }

    /// A method call to `destination`.
    pub(crate) fn method_call(
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<Value>,
    ) -> Self {
        Self {
            path: Some(path.to_owned()),
            interface: Some(interface.to_owned()),
            member: Some(member.to_owned()),
            destination: Some(destination.to_owned()),
            body,
            ..Self::new(Kind::MethodCall)
        }
    }

    /// A signal from `path` (the tests' fake bus and players send them).
    #[cfg(test)]
    pub(crate) fn signal(path: &str, interface: &str, member: &str, body: Vec<Value>) -> Self {
        Self {
            path: Some(path.to_owned()),
            interface: Some(interface.to_owned()),
            member: Some(member.to_owned()),
            body,
            ..Self::new(Kind::Signal)
        }
    }

    /// The reply to `call`.
    pub(crate) fn method_return(call: &Message, body: Vec<Value>) -> Self {
        Self {
            reply_serial: Some(call.serial),
            destination: call.sender.clone(),
            body,
            ..Self::new(Kind::MethodReturn)
        }
    }

    /// An error reply to `call`, with a text.
    pub(crate) fn error(call: &Message, name: &str, text: &str) -> Self {
        Self {
            error_name: Some(name.to_owned()),
            reply_serial: Some(call.serial),
            destination: call.sender.clone(),
            body: vec![Value::Str(text.to_owned())],
            ..Self::new(Kind::Error)
        }
    }

    /// Whether the sender of this method call waits for a reply.
    pub(crate) fn expects_reply(&self) -> bool {
        self.kind == Kind::MethodCall && self.flags & NO_REPLY_EXPECTED == 0
    }

    /// `member` of `interface` on `path`, as a signal.
    pub(crate) fn is_signal(&self, path: &str, interface: &str, member: &str) -> bool {
        self.kind == Kind::Signal
            && self.path.as_deref() == Some(path)
            && self.interface.as_deref() == Some(interface)
            && self.member.as_deref() == Some(member)
    }

    /// The message little-endian on the wire.
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        let required = match self.kind {
            Kind::MethodCall => self.path.is_some() && self.member.is_some(),
            Kind::Signal => {
                self.path.is_some() && self.interface.is_some() && self.member.is_some()
            }
            Kind::MethodReturn => self.reply_serial.is_some(),
            Kind::Error => self.error_name.is_some() && self.reply_serial.is_some(),
        };
        if !required || self.serial == 0 {
            return Err(WireError::Malformed);
        }
        let mut body = Writer::default();
        let mut signature = String::new();
        for value in &self.body {
            value.write_signature(&mut signature);
            body.value(value)?;
        }
        split_signature(signature.as_bytes())?;

        let mut fields = Vec::new();
        let mut field = |code: u8, value: Value| {
            fields.push(Value::Struct(vec![
                Value::Byte(code),
                Value::Variant(Box::new(value)),
            ]));
        };
        if let Some(path) = &self.path {
            field(FIELD_PATH, Value::ObjectPath(path.clone()));
        }
        if let Some(interface) = &self.interface {
            field(FIELD_INTERFACE, Value::Str(interface.clone()));
        }
        if let Some(member) = &self.member {
            field(FIELD_MEMBER, Value::Str(member.clone()));
        }
        if let Some(name) = &self.error_name {
            field(FIELD_ERROR_NAME, Value::Str(name.clone()));
        }
        if let Some(serial) = self.reply_serial {
            field(FIELD_REPLY_SERIAL, Value::U32(serial));
        }
        if let Some(destination) = &self.destination {
            field(FIELD_DESTINATION, Value::Str(destination.clone()));
        }
        if let Some(sender) = &self.sender {
            field(FIELD_SENDER, Value::Str(sender.clone()));
        }
        if !signature.is_empty() {
            field(FIELD_SIGNATURE, Value::Signature(signature));
        }

        let body_length = u32::try_from(body.bytes.len()).map_err(|_| WireError::TooLarge)?;
        let mut out = Writer::default();
        out.bytes
            .extend_from_slice(&[b'l', self.kind.code(), self.flags, 1]);
        out.u32(body_length);
        out.u32(self.serial);
        out.value(&Value::Array("(yv)".to_owned(), fields))?;
        out.pad(8);
        out.bytes.extend_from_slice(&body.bytes);
        Ok(out.bytes)
    }

    /// Reads one whole message (exactly [`message_length`] bytes).
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        let (mut message, signature, body_start) = Self::decode_header(bytes)?;
        let mut reader = Reader {
            bytes,
            at: body_start,
            big_endian: bytes[0] == b'B',
            budget: VALUE_BUDGET,
        };
        for single in split_signature(signature.as_bytes())? {
            message.body.push(reader.value(single, 0)?);
        }
        if reader.at != bytes.len() {
            return Err(WireError::Malformed);
        }
        Ok(message)
    }

    /// The header of a whole message, its body signature and where its body starts.
    fn decode_header(bytes: &[u8]) -> Result<(Self, String, usize)> {
        let start: &[u8; 16] = bytes
            .get(..16)
            .and_then(|start| start.try_into().ok())
            .ok_or(WireError::Truncated)?;
        if message_length(start)? != bytes.len() {
            return Err(WireError::Malformed);
        }
        let kind = Kind::from_code(start[1]).ok_or(WireError::UnknownKind)?;
        let mut reader = Reader {
            bytes,
            at: 4,
            big_endian: start[0] == b'B',
            budget: VALUE_BUDGET,
        };
        let body_length = usize::try_from(reader.u32()?).map_err(|_| WireError::TooLarge)?;
        let mut message = Self::new(kind);
        message.flags = start[2];
        message.serial = reader.u32()?;
        let mut signature = String::new();
        let fields = reader.value(b"a(yv)", 0)?;
        for field in fields.as_array().unwrap_or(&[]) {
            let Value::Struct(parts) = field else {
                return Err(WireError::Malformed);
            };
            let (Some(Value::Byte(code)), Some(value)) = (parts.first(), parts.get(1)) else {
                return Err(WireError::Malformed);
            };
            let text = || value.as_str().map(str::to_owned);
            // Unknown fields are ignored, as the protocol asks.
            match *code {
                FIELD_PATH => message.path = text(),
                FIELD_INTERFACE => message.interface = text(),
                FIELD_MEMBER => message.member = text(),
                FIELD_ERROR_NAME => message.error_name = text(),
                FIELD_REPLY_SERIAL => {
                    message.reply_serial = match value.unwrapped() {
                        Value::U32(serial) => Some(*serial),
                        _ => return Err(WireError::Malformed),
                    }
                }
                FIELD_DESTINATION => message.destination = text(),
                FIELD_SENDER => message.sender = text(),
                FIELD_SIGNATURE => match value.unwrapped() {
                    Value::Signature(text) => signature.clone_from(text),
                    _ => return Err(WireError::Malformed),
                },
                _ => {}
            }
        }
        reader.align(8)?;
        if reader.at.checked_add(body_length) != Some(bytes.len()) {
            return Err(WireError::Malformed);
        }
        Ok((message, signature, reader.at))
    }

    /// The reply serial of a whole message whose body could not be read, so that a waiting call
    /// fails at once instead of timing out.
    pub(crate) fn reply_serial_of(bytes: &[u8]) -> Option<u32> {
        Self::decode_header(bytes)
            .ok()
            .and_then(|(message, _, _)| message.reply_serial)
    }

    /// The text of an error reply.
    pub(crate) fn error_text(&self) -> &str {
        self.body.first().and_then(Value::as_str).unwrap_or("")
    }
}

/// The length of a whole message, from its first 16 bytes.
pub(crate) fn message_length(start: &[u8; 16]) -> Result<usize> {
    let big_endian = match start[0] {
        b'l' => false,
        b'B' => true,
        _ => return Err(WireError::Malformed),
    };
    if start[3] != 1 {
        // Only protocol version 1 exists.
        return Err(WireError::Malformed);
    }
    let word = |at: usize| {
        let bytes = [start[at], start[at + 1], start[at + 2], start[at + 3]];
        let value = if big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        };
        usize::try_from(value).unwrap_or(usize::MAX)
    };
    let (body, fields) = (word(4), word(12));
    if fields > MAX_ARRAY {
        return Err(WireError::TooLarge);
    }
    let header = (16 + fields).next_multiple_of(8);
    header.checked_add(body).ok_or(WireError::TooLarge)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Hex text (whitespace ignored) to bytes.
    pub(crate) fn unhex(text: &str) -> Vec<u8> {
        let digits: Vec<u8> = text
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect();
        digits
            .chunks(2)
            .map(|pair| {
                let text = std::str::from_utf8(pair).expect("ascii");
                u8::from_str_radix(text, 16).expect("hex digit pair")
            })
            .collect()
    }

    // Reference messages written by GLib's `GDBusMessage::to_blob` (an implementation independent
    // of this one), in both byte orders.
    const HELLO_LE: &str = include_str!("../../testdata/dbus/hello-le.hex");
    const GETALL_CALL_LE: &str = include_str!("../../testdata/dbus/getall-call-le.hex");
    const SET_VOLUME_LE: &str = include_str!("../../testdata/dbus/set-volume-le.hex");
    const GETALL_REPLY_LE: &str = include_str!("../../testdata/dbus/getall-reply-le.hex");
    const GETALL_REPLY_BE: &str = include_str!("../../testdata/dbus/getall-reply-be.hex");
    const PROPS_CHANGED_BE: &str = include_str!("../../testdata/dbus/props-changed-be.hex");
    const ERROR_LE: &str = include_str!("../../testdata/dbus/error-le.hex");
    const ALL_TYPES_LE: &str = include_str!("../../testdata/dbus/all-types-le.hex");
    const ALL_TYPES_BE: &str = include_str!("../../testdata/dbus/all-types-be.hex");

    fn decode(hex: &str) -> Message {
        let bytes = unhex(hex);
        let start: &[u8; 16] = bytes[..16].try_into().unwrap();
        assert_eq!(message_length(start), Ok(bytes.len()));
        Message::decode(&bytes).expect("decodes")
    }

    fn string(text: &str) -> Value {
        Value::Str(text.to_owned())
    }

    fn variant(value: Value) -> Value {
        Value::Variant(Box::new(value))
    }

    fn entry(key: &str, value: Value) -> Value {
        Value::DictEntry(Box::new(string(key)), Box::new(variant(value)))
    }

    fn dict(entries: Vec<Value>) -> Value {
        Value::Array("{sv}".to_owned(), entries)
    }

    #[test]
    fn glib_method_calls_decode_to_what_this_client_sends() {
        let hello = decode(HELLO_LE);
        let mut expected = Message::method_call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            Vec::new(),
        );
        expected.serial = 1;
        assert_eq!(hello, expected);

        let get_all = decode(GETALL_CALL_LE);
        let mut expected = Message::method_call(
            ":1.42",
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties",
            "GetAll",
            vec![string("org.mpris.MediaPlayer2.Player")],
        );
        expected.serial = 7;
        expected.flags = NO_AUTO_START;
        assert_eq!(get_all, expected);

        let set = decode(SET_VOLUME_LE);
        assert_eq!(set.member.as_deref(), Some("Set"));
        assert_eq!(
            set.body,
            vec![
                string("org.mpris.MediaPlayer2.Player"),
                string("Volume"),
                variant(Value::Double(0.25)),
            ]
        );
    }

    #[test]
    fn this_clients_encoding_decodes_back_and_matches_glibs_body_bytes() {
        // GLib orders the header fields differently, so whole messages differ; the bodies (and
        // the fixed part of the header) must be byte-identical.
        let reference = unhex(SET_VOLUME_LE);
        let mut message = Message::decode(&reference).unwrap();
        let encoded = message.encode().unwrap();
        assert_eq!(Message::decode(&encoded).unwrap(), message);
        assert_eq!(
            encoded[..4],
            reference[..4],
            "byte order, type, flags, version"
        );
        assert_eq!(encoded[4..8], reference[4..8], "the body length");
        let body = |bytes: &[u8]| {
            bytes[bytes.len() - u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize..]
                .to_vec()
        };
        assert_eq!(body(&encoded), body(&reference));
        message.serial = 0;
        assert_eq!(message.encode(), Err(WireError::Malformed), "serial 0");
    }

    fn check_getall_reply(reply: &Message) {
        assert_eq!(reply.kind, Kind::MethodReturn);
        assert_eq!(reply.serial, 2001);
        assert_eq!(reply.reply_serial, Some(7));
        assert_eq!(reply.sender.as_deref(), Some(":1.42"));
        assert_eq!(reply.destination.as_deref(), Some(":1.7"));
        let [properties] = reply.body.as_slice() else {
            panic!("one dictionary: {:?}", reply.body);
        };
        assert_eq!(
            properties
                .dict_get("PlaybackStatus")
                .and_then(Value::as_str),
            Some("Playing")
        );
        assert_eq!(
            properties.dict_get("Position").and_then(Value::as_integer),
            Some(61_000_000)
        );
        assert_eq!(
            properties.dict_get("Volume").and_then(Value::as_f64),
            Some(0.8)
        );
        assert_eq!(
            properties.dict_get("CanGoNext").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            properties
                .dict_get("CanGoPrevious")
                .and_then(Value::as_bool),
            Some(false)
        );
        let metadata = properties.dict_get("Metadata").expect("metadata");
        assert_eq!(
            metadata.dict_get("xesam:title").and_then(Value::as_str),
            Some("Caf\u{e9} \u{e0} la Mode")
        );
        assert_eq!(
            metadata.dict_get("mpris:length").map(Value::unwrapped),
            Some(&Value::U64(210_000_000)),
            "Spotify's unsigned length"
        );
        assert_eq!(
            metadata.dict_get("mpris:trackid").map(Value::unwrapped),
            Some(&Value::ObjectPath("/com/spotify/track/abc123".to_owned()))
        );
        let artists: Vec<&str> = metadata
            .dict_get("xesam:artist")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(artists, ["Artist A", "Artist B"]);
        assert_eq!(
            metadata
                .dict_get("xesam:trackNumber")
                .and_then(Value::as_integer),
            Some(3)
        );
        assert_eq!(metadata.dict_entries().count(), 9);
        assert_eq!(properties.dict_entries().count(), 12);
    }

    #[test]
    fn a_glib_getall_reply_decodes_in_both_byte_orders() {
        let little = decode(GETALL_REPLY_LE);
        let big = decode(GETALL_REPLY_BE);
        check_getall_reply(&little);
        check_getall_reply(&big);
        assert_eq!(little, big);
        // And it survives this client's encoder (little-endian) unchanged.
        let again = Message::decode(&big.encode().unwrap()).unwrap();
        assert_eq!(again, big);
    }

    #[test]
    fn a_big_endian_properties_changed_signal_and_an_error_decode() {
        let signal = decode(PROPS_CHANGED_BE);
        assert!(signal.is_signal(
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged"
        ));
        assert_eq!(signal.serial, 33);
        assert_eq!(signal.sender.as_deref(), Some(":1.42"));
        assert_eq!(
            signal.body[0].as_str(),
            Some("org.mpris.MediaPlayer2.Player")
        );
        assert_eq!(
            signal.body[1]
                .dict_get("PlaybackStatus")
                .and_then(Value::as_str),
            Some("Paused")
        );
        assert_eq!(
            signal.body[2],
            Value::Array("s".to_owned(), vec![string("Position")])
        );

        let error = decode(ERROR_LE);
        assert_eq!(error.kind, Kind::Error);
        assert_eq!(
            error.error_name.as_deref(),
            Some("org.freedesktop.DBus.Error.UnknownMethod")
        );
        assert_eq!(error.reply_serial, Some(12));
        assert_eq!(error.error_text(), "No such method");
    }

    /// The body GLib was given as one tuple: a body is the tuple's elements.
    fn all_types_body() -> Vec<Value> {
        vec![
            Value::Byte(0xFE),
            Value::Bool(true),
            Value::I16(-2),
            Value::U16(65_534),
            Value::I32(-100_000),
            Value::U32(4_000_000_000),
            Value::I64(-(1 << 40)),
            Value::U64((1 << 63) + 5),
            Value::Double(-1.5),
            string("s\u{fc}\u{df}"),
            Value::ObjectPath("/a/b".to_owned()),
            Value::Signature("a{sv}".to_owned()),
            variant(Value::Struct(vec![Value::Bool(false), string("in")])),
            Value::U64(7),
            Value::Struct(vec![
                Value::I32(-9),
                Value::Array(
                    "{ss}".to_owned(),
                    vec![
                        Value::DictEntry(Box::new(string("k")), Box::new(string("v"))),
                        Value::DictEntry(Box::new(string("x")), Box::new(string("y"))),
                    ],
                ),
            ]),
            Value::Array(
                "ai".to_owned(),
                vec![
                    Value::Array("i".to_owned(), Vec::new()),
                    Value::Array("i".to_owned(), vec![Value::I32(1), Value::I32(2)]),
                ],
            ),
        ]
    }

    #[test]
    fn every_basic_type_and_nested_containers_decode_in_both_byte_orders() {
        for hex in [ALL_TYPES_LE, ALL_TYPES_BE] {
            let message = decode(hex);
            assert_eq!(message.body, all_types_body());
        }
        // This encoder writes the same body bytes as GLib.
        let reference = unhex(ALL_TYPES_LE);
        let mut ours = Message::signal("/t", "t.T", "All", all_types_body());
        ours.serial = 5;
        let ours = ours.encode().unwrap();
        let body_length = u32::from_le_bytes(reference[4..8].try_into().unwrap()) as usize;
        assert_eq!(
            ours[ours.len() - body_length..],
            reference[reference.len() - body_length..]
        );
    }

    #[test]
    fn byte_arrays_unix_fds_and_empty_containers_round_trip() {
        let body = vec![
            Value::Bytes(vec![1, 2, 3]),
            Value::Bytes(Vec::new()),
            Value::UnixFd(3),
            // An empty array of 8-aligned elements still pads to its first element.
            Value::Array("(xs)".to_owned(), Vec::new()),
            Value::Array("{sv}".to_owned(), Vec::new()),
            variant(variant(Value::Byte(9))),
            Value::Array("s".to_owned(), vec![string(""), string("\u{1F3B5}")]),
        ];
        let mut message = Message::signal("/p", "a.B", "C", body.clone());
        message.serial = 77;
        message.sender = Some(":1.9".to_owned());
        let bytes = message.encode().unwrap();
        assert_eq!(
            message_length(bytes[..16].try_into().unwrap()),
            Ok(bytes.len())
        );
        let back = Message::decode(&bytes).unwrap();
        assert_eq!(back, message);
        assert_eq!(back.body, body);
    }

    #[test]
    fn values_that_do_not_match_their_type_are_not_encoded() {
        let mut message = Message::signal(
            "/p",
            "a.B",
            "C",
            vec![Value::Array("s".to_owned(), vec![Value::I32(1)])],
        );
        message.serial = 1;
        assert_eq!(message.encode(), Err(WireError::Signature));
        message.body = vec![Value::Struct(Vec::new())];
        assert_eq!(message.encode(), Err(WireError::Signature));
        message.body = vec![string("nul\0inside")];
        assert_eq!(message.encode(), Err(WireError::Malformed));
        message.body = vec![Value::Array("{vs}".to_owned(), Vec::new())];
        assert_eq!(message.encode(), Err(WireError::Signature), "a variant key");
        let mut call = Message::method_call("d.e", "/p", "a.B", "C", Vec::new());
        call.serial = 1;
        call.member = None;
        assert_eq!(call.encode(), Err(WireError::Malformed), "no member");
    }

    #[test]
    fn signatures_are_validated() {
        for valid in [
            "y",
            "a{sv}",
            "(ia{ss})",
            "aai",
            "v",
            "a(yv)",
            "a{oa{sa{sv}}}",
        ] {
            assert_eq!(
                complete_type_len(valid.as_bytes()),
                Ok(valid.len()),
                "{valid}"
            );
        }
        for invalid in [
            "", "a", "()", "(i", "{sv}", "a{vs}", "a{s}", "a{sii}", "z", ")", "a{sv",
        ] {
            assert!(complete_type_len(invalid.as_bytes()).is_err(), "{invalid}");
        }
        assert_eq!(
            split_signature(b"sa{sv}as").unwrap(),
            [&b"s"[..], b"a{sv}", b"as"]
        );
        assert!(split_signature(b"").unwrap().is_empty(), "an empty body");
        assert!(split_signature(b"sa{").is_err());
        let deep_arrays = "a".repeat(33) + "y";
        assert_eq!(
            complete_type_len(deep_arrays.as_bytes()),
            Err(WireError::TooLarge)
        );
        let deep_structs = "(".repeat(33) + "y" + &")".repeat(33);
        assert_eq!(
            complete_type_len(deep_structs.as_bytes()),
            Err(WireError::TooLarge)
        );
        assert!(split_signature("y".repeat(256).as_bytes()).is_err());
    }

    /// Bytes for a signal whose body is `body_signature` + `body` (already marshalled,
    /// little-endian), for feeding the decoder hand-made bodies.
    fn raw_signal(body_signature: &str, body: &[u8]) -> Vec<u8> {
        let mut out = Writer::default();
        out.bytes.extend_from_slice(&[b'l', 4, 0, 1]);
        out.u32(u32::try_from(body.len()).unwrap());
        out.u32(1);
        out.value(&Value::Array(
            "(yv)".to_owned(),
            vec![
                Value::Struct(vec![
                    Value::Byte(FIELD_PATH),
                    variant(Value::ObjectPath("/p".to_owned())),
                ]),
                Value::Struct(vec![Value::Byte(FIELD_INTERFACE), variant(string("a.B"))]),
                Value::Struct(vec![Value::Byte(FIELD_MEMBER), variant(string("C"))]),
                Value::Struct(vec![
                    Value::Byte(FIELD_SIGNATURE),
                    variant(Value::Signature(body_signature.to_owned())),
                ]),
            ],
        ))
        .unwrap();
        out.pad(8);
        out.bytes.extend_from_slice(body);
        out.bytes
    }

    #[test]
    fn corrupt_and_hostile_messages_are_refused_without_panicking() {
        let good = unhex(GETALL_REPLY_LE);
        // Every truncation is refused.
        for length in 0..good.len() {
            assert!(Message::decode(&good[..length]).is_err(), "length {length}");
        }
        // Flipping any single byte never panics (it may still decode).
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 0xA5;
            let _ = Message::decode(&bad);
        }
        let mut bad = good.clone();
        bad[0] = b'X';
        assert_eq!(
            Message::decode(&bad),
            Err(WireError::Malformed),
            "byte order"
        );
        let mut bad = good.clone();
        bad[3] = 2;
        assert_eq!(Message::decode(&bad), Err(WireError::Malformed), "version");
        let mut bad = good.clone();
        bad[1] = 9;
        assert_eq!(Message::decode(&bad), Err(WireError::UnknownKind));
        assert_eq!(Message::reply_serial_of(&good), Some(7));

        // A string without its nul.
        let bad = raw_signal("s", &[1, 0, 0, 0, b'a', b'b']);
        assert!(Message::decode(&bad).is_err());
        // An array claiming more than the protocol allows.
        let mut body = Vec::new();
        body.extend_from_slice(&u32::try_from(MAX_ARRAY + 1).unwrap().to_le_bytes());
        assert_eq!(
            Message::decode(&raw_signal("ai", &body)),
            Err(WireError::TooLarge)
        );
        // A variant nested past the depth limit.
        let mut body = Vec::new();
        for _ in 0..70 {
            body.extend_from_slice(&[1, b'v', 0]);
        }
        body.extend_from_slice(&[1, b'y', 0, 7]);
        assert_eq!(
            Message::decode(&raw_signal("v", &body)),
            Err(WireError::TooLarge)
        );
        // A variant whose signature holds two types.
        assert!(Message::decode(&raw_signal("v", &[2, b'y', b'y', 0, 1, 2])).is_err());
        // An array whose elements overrun its length.
        let body = [6, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0];
        assert_eq!(
            Message::decode(&raw_signal("ai", &body)),
            Err(WireError::Malformed)
        );
        // More values than the budget: 150 000 variants of one byte each are 300 000 values in a
        // 600 KB message.
        let mut body = Vec::new();
        let count = 150_000u32;
        body.extend_from_slice(&(count * 4).to_le_bytes());
        for _ in 0..count {
            body.extend_from_slice(&[1, b'y', 0, 1]);
        }
        assert_eq!(
            Message::decode(&raw_signal("av", &body)),
            Err(WireError::TooComplex)
        );
    }

    #[test]
    fn message_length_reads_both_byte_orders_and_refuses_nonsense() {
        let little = unhex(GETALL_REPLY_LE);
        let big = unhex(GETALL_REPLY_BE);
        assert_eq!(
            message_length(little[..16].try_into().unwrap()),
            Ok(little.len())
        );
        assert_eq!(message_length(big[..16].try_into().unwrap()), Ok(big.len()));
        let mut start = [0u8; 16];
        start.copy_from_slice(&little[..16]);
        start[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(message_length(&start), Err(WireError::TooLarge));
    }

    #[test]
    fn value_helpers_look_through_variants() {
        let value = variant(variant(Value::U32(5)));
        assert_eq!(value.as_integer(), Some(5));
        assert_eq!(value.as_f64(), Some(5.0));
        assert_eq!(Value::Double(2.9).as_integer(), Some(2));
        assert_eq!(Value::Double(f64::NAN).as_integer(), None);
        assert_eq!(Value::Double(1e300).as_integer(), None);
        assert_eq!(string("x").as_integer(), None);
        let map = dict(vec![entry("a", Value::Bool(true)), entry("b", string("t"))]);
        assert_eq!(map.dict_get("a").and_then(Value::as_bool), Some(true));
        assert_eq!(map.dict_get("b").and_then(Value::as_str), Some("t"));
        assert!(map.dict_get("c").is_none());
        assert_eq!(string("x").dict_entries().count(), 0);
        assert_eq!(map.signature(), "a{sv}");
    }
}
