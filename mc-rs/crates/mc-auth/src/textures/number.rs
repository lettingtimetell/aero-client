//! Java's `Long.parseLong` and `Double.parseDouble`, which Gson's `nextLong` falls back on for
//! a quoted number.

use crate::game_profile::java_decimal_digit;

/// Whether Java's `Long.parseLong(text)` succeeds: an optional sign, then decimal digits of any
/// script, within the range of a `long`.
pub(super) fn java_long(text: &[u16]) -> bool {
    let (negative, digits) = match text.split_first() {
        Some((&sign, rest)) if sign == u16::from(b'-') => (true, rest),
        Some((&sign, rest)) if sign == u16::from(b'+') => (false, rest),
        Some(_) => (false, text),
        None => return false,
    };
    let limit = if negative {
        1_u64 << 63
    } else {
        (1_u64 << 63) - 1
    };
    let mut value = 0_u64;
    for &c in digits {
        let Some(digit) = java_decimal_digit(u32::from(c)) else {
            return false;
        };
        match value
            .checked_mul(10)
            .and_then(|value| value.checked_add(u64::from(digit)))
        {
            Some(next) if next <= limit => value = next,
            _ => return false,
        }
    }
    !digits.is_empty()
}

/// Whether Java's `Double.parseDouble(text)` succeeds with a value that survives the cast to
/// `long` and back, which is the rest of Gson's `nextLong`. The cast saturates, so `2^63` and
/// `-2^63` pass, and NaN fails.
pub(super) fn java_double_is_long(text: &[u16]) -> bool {
    java_double(text).is_some_and(|value| value as i64 as f64 == value)
}

/// Java's `Double.parseDouble`; `None` where it throws.
fn java_double(text: &[u16]) -> Option<f64> {
    // `String.trim`: code units up to U+0020 at either end.
    let start = text.iter().position(|&c| c > 0x20)?;
    let end = text.iter().rposition(|&c| c > 0x20)? + 1;
    // Nothing but ASCII can be valid from here on.
    let text: Vec<u8> = text[start..end]
        .iter()
        .map(|&c| u8::try_from(c).ok().filter(u8::is_ascii))
        .collect::<Option<_>>()?;
    let (negative, unsigned) = match text.split_first()? {
        (b'-', rest) => (true, rest),
        (b'+', rest) => (false, rest),
        _ => (false, &text[..]),
    };
    let sign = if negative { -1.0 } else { 1.0 };
    match unsigned.first()? {
        b'N' => return (unsigned == b"NaN").then_some(f64::NAN),
        b'I' => return (unsigned == b"Infinity").then_some(sign * f64::INFINITY),
        b'0' if matches!(unsigned.get(1), Some(b'x' | b'X')) => {
            return hex_double(&unsigned[2..]).map(|magnitude| sign * magnitude);
        }
        _ => {}
    }
    // Digits with at most one point, an optional exponent, and at most one type suffix.
    let mut i = 0;
    let mut digits = 0;
    let mut point = false;
    while let Some(&c) = unsigned.get(i) {
        match c {
            b'0'..=b'9' => digits += 1,
            b'.' if point => return None,
            b'.' => point = true,
            _ => break,
        }
        i += 1;
    }
    if digits == 0 {
        return None;
    }
    if matches!(unsigned.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(unsigned.get(i)?, b'-' | b'+') {
            i += 1;
        }
        let exponent = i;
        while unsigned.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == exponent {
            return None;
        }
    }
    if !matches!(&unsigned[i..], [] | [b'f' | b'F' | b'd' | b'D']) {
        return None;
    }
    // Rust's parser rounds to nearest like Java 8's.
    let magnitude: f64 = std::str::from_utf8(&unsigned[..i]).ok()?.parse().ok()?;
    Some(sign * magnitude)
}

/// The magnitude of a hexadecimal `Double.parseDouble` string after its `0x`: hex digits with
/// an optional point, `p` and a signed decimal power of two, and an optional type suffix.
/// Rounded to nearest, ties to even.
fn hex_double(text: &[u8]) -> Option<f64> {
    let hex_digits = |from: usize| {
        from + text[from..]
            .iter()
            .take_while(|c| c.is_ascii_hexdigit())
            .count()
    };
    let integer_end = hex_digits(0);
    let (fraction_start, fraction_end) = if text.get(integer_end) == Some(&b'.') {
        (integer_end + 1, hex_digits(integer_end + 1))
    } else {
        (integer_end, integer_end)
    };
    if integer_end == 0 && fraction_end == fraction_start {
        return None;
    }
    let mut i = fraction_end;
    if !matches!(text.get(i), Some(b'p' | b'P')) {
        return None;
    }
    i += 1;
    let exponent_sign = match text.get(i) {
        Some(b'-') => {
            i += 1;
            -1
        }
        Some(b'+') => {
            i += 1;
            1
        }
        _ => 1,
    };
    let exponent_start = i;
    while text.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if i == exponent_start || !matches!(&text[i..], [] | [b'f' | b'F' | b'd' | b'D']) {
        return None;
    }
    // Any power past 2^40 rounds to infinity or zero alike.
    let power = text[exponent_start..i].iter().fold(0_i64, |power, &c| {
        (power * 10 + i64::from(c - b'0')).min(1 << 40)
    });

    let digit = |c: &u8| char::from(*c).to_digit(16).unwrap_or(0);
    let digits: Vec<u32> = text[..integer_end]
        .iter()
        .chain(&text[fraction_start..fraction_end])
        .map(digit)
        .skip_while(|&digit| digit == 0)
        .collect();
    if digits.is_empty() {
        return Some(0.0);
    }
    // The first 15 digits (at most 60 bits) exactly; the rest only as "more than zero".
    let taken = digits.len().min(15);
    let mantissa = digits[..taken]
        .iter()
        .fold(0_u64, |mantissa, &digit| mantissa << 4 | u64::from(digit));
    let sticky = digits[taken..].iter().any(|&digit| digit != 0);
    let exponent = exponent_sign * power - 4 * (fraction_end - fraction_start) as i64
        + 4 * (digits.len() - taken) as i64;
    Some(round_to_double(mantissa, sticky, exponent))
}

/// `(mantissa + d) * 2^exponent` rounded to the nearest double, ties to even, where `0 <= d < 1`
/// and `d > 0` exactly when `sticky`. `mantissa` is not zero.
fn round_to_double(mantissa: u64, sticky: bool, exponent: i64) -> f64 {
    let bits = i64::from(64 - mantissa.leading_zeros());
    // Bits beyond 53 significant ones, or below 2^-1074, are rounded off.
    let shift = (bits - 53).max(-1074 - exponent);
    let (kept, exponent) = if shift <= 0 {
        // Exact: `sticky` needs more than 15 digits, which makes `shift` positive.
        (mantissa, exponent)
    } else if shift > bits {
        // Less than half of the smallest step.
        (0, exponent + shift)
    } else {
        let shift_bits = shift as u32;
        let kept = mantissa >> shift_bits;
        let rest = mantissa & ((1 << shift_bits) - 1);
        let half = 1 << (shift_bits - 1);
        let round_up = rest > half || (rest == half && (sticky || kept & 1 == 1));
        (kept + u64::from(round_up), exponent + shift)
    };
    if kept == 0 {
        return 0.0;
    }
    if i64::from(64 - kept.leading_zeros()) - 1 + exponent > 1023 {
        return f64::INFINITY;
    }
    // Exact from here: `kept` has at most 54 bits and `exponent` is at least -1074.
    let power = if exponent >= -1022 {
        f64::from_bits(((exponent + 1023) as u64) << 52)
    } else {
        f64::from_bits(1 << (exponent + 1074))
    };
    kept as f64 * power
}
