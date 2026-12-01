//! Shared by the protocol-5 integration tests: byte comparison of frames that says, for a
//! difference inside a gzip NBT blob, whether only the deflate data differs.

#![allow(dead_code)]

use std::io::Read;

use flate2::read::DeflateDecoder;

/// Lower-case hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parse lower- or upper-case hex.
pub fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("hex"))
        .collect()
}

/// A gzip NBT blob starting at `at`: an `i16` length, then `1f 8b 08`.
pub fn gzip_blob_at(bytes: &[u8], at: usize) -> Option<&[u8]> {
    let head = bytes.get(at..at + 5)?;
    let len = i16::from_be_bytes([head[0], head[1]]);
    if len <= 0 || head[2..5] != [0x1F, 0x8B, 0x08] {
        return None;
    }
    bytes.get(at + 2..at + 2 + len as usize)
}

/// The inflated content of a single-member gzip blob with a ten-byte header, if it is one.
pub fn inflate_member(blob: &[u8]) -> Option<Vec<u8>> {
    let body = blob.get(10..blob.len().checked_sub(8)?)?;
    let mut out = Vec::new();
    DeflateDecoder::new(body).read_to_end(&mut out).ok()?;
    Some(out)
}

/// Byte equality, gzip NBT blobs included: their deflate data is the JDK's too. A failure names
/// the first differing byte and, when it lies inside a gzip blob both frames hold at the same
/// place, whether that blob's inflated NBT still matches (only the deflate data differs).
pub fn assert_wire_eq(name: &str, ours: &[u8], java: &[u8]) {
    if ours == java {
        return;
    }
    let first = ours
        .iter()
        .zip(java)
        .position(|(a, b)| a != b)
        .unwrap_or(ours.len().min(java.len()));
    let mut detail = String::new();
    let mut at = 0;
    // `<=`: a blob whose deflate data has another length differs first in its length prefix.
    while at <= first {
        if let (Some(a), Some(b)) = (gzip_blob_at(ours, at), gzip_blob_at(java, at)) {
            if first < at + 2 + a.len().max(b.len()) {
                let ours_nbt = inflate_member(a);
                let same_nbt = ours_nbt.is_some() && ours_nbt == inflate_member(b);
                detail = format!(
                    " (inside the gzip blob at byte {at}; its inflated NBT {})",
                    if same_nbt {
                        "matches: only the deflate data differs"
                    } else {
                        "differs"
                    }
                );
                break;
            }
            at += 2 + a.len();
            continue;
        }
        at += 1;
    }
    panic!(
        "{name}: first difference at byte {first}{detail}\n  vanilla: {}\n  ours:    {}",
        hex(java),
        hex(ours)
    );
}
