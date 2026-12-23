//! The encrypted datagrams of the UDP connection: one audio payload each.
//!
//! ```text
//! AE | protocol | session (4) | counter (8) | AES-128-GCM of the payload | tag (16)
//! ```
//!
//! The first 14 bytes are the additional data. The nonce is four zero bytes and the counter: it
//! starts at 1 and grows by one with every datagram of a direction, and every direction of every
//! session has its own key, so no nonce is ever used twice.

use aes_gcm::aead::generic_array::GenericArray;
use aes_gcm::{AeadInPlace, Aes128Gcm, KeyInit};

use crate::wire::{MAX_PAYLOAD, PROTOCOL};

/// The first byte of every datagram.
const MAGIC: u8 = 0xAE;
/// The bytes in front of the encrypted payload.
const HEADER: usize = 14;
/// The bytes behind it.
const TAG: usize = 16;
/// The longest datagram.
pub(crate) const MAX_DATAGRAM: usize = HEADER + MAX_PAYLOAD + TAG;
/// How far behind the newest counter a late datagram may be: less than this many.
const WINDOW: u64 = 128;

fn nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(&counter.to_be_bytes());
    nonce
}

/// Encrypts the datagrams of one direction.
pub(crate) struct Sealer {
    aead: Aes128Gcm,
    session: u32,
    /// The counter of the last datagram.
    counter: u64,
}

impl Sealer {
    pub(crate) fn new(key: &[u8; 16], session: u32) -> Sealer {
        Sealer::starting_after(key, session, 0)
    }

    /// A direction whose last datagram had the counter `counter` (the examples of the protocol).
    pub(crate) fn starting_after(key: &[u8; 16], session: u32, counter: u64) -> Sealer {
        Sealer {
            aead: Aes128Gcm::new(GenericArray::from_slice(key)),
            session,
            counter,
        }
    }

    /// Makes the next datagram, in place of what `out` held. False, and nothing to send, for a
    /// payload that does not fit.
    pub(crate) fn seal(&mut self, payload: &[u8], out: &mut Vec<u8>) -> bool {
        out.clear();
        if payload.len() > MAX_PAYLOAD {
            return false;
        }
        self.counter += 1;
        let mut header = [0; HEADER];
        header[0] = MAGIC;
        header[1] = PROTOCOL;
        header[2..6].copy_from_slice(&self.session.to_be_bytes());
        header[6..].copy_from_slice(&self.counter.to_be_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(payload);
        let sealed = self.aead.encrypt_in_place_detached(
            GenericArray::from_slice(&nonce(self.counter)),
            &header,
            &mut out[HEADER..],
        );
        match sealed {
            Ok(tag) => {
                out.extend_from_slice(&tag);
                true
            }
            Err(_) => {
                out.clear();
                false
            }
        }
    }
}

/// Decrypts the datagrams of one direction, each only once.
pub(crate) struct Opener {
    aead: Aes128Gcm,
    session: u32,
    seen: ReplayWindow,
}

impl Opener {
    pub(crate) fn new(key: &[u8; 16], session: u32) -> Opener {
        Opener {
            aead: Aes128Gcm::new(GenericArray::from_slice(key)),
            session,
            seen: ReplayWindow::default(),
        }
    }

    /// Puts the payload of a datagram into `out`. False for everything that is to be dropped
    /// without an answer: not one of ours, another session, too old, seen before, or forged.
    pub(crate) fn open(&mut self, datagram: &[u8], out: &mut Vec<u8>) -> bool {
        out.clear();
        if datagram.len() < HEADER + TAG || datagram.len() > MAX_DATAGRAM {
            return false;
        }
        let (header, rest) = datagram.split_at(HEADER);
        let (sealed, tag) = rest.split_at(rest.len() - TAG);
        let mut session = [0; 4];
        session.copy_from_slice(&header[2..6]);
        let mut counter = [0; 8];
        counter.copy_from_slice(&header[6..]);
        let counter = u64::from_be_bytes(counter);
        if header[0] != MAGIC
            || header[1] != PROTOCOL
            || u32::from_be_bytes(session) != self.session
            || !self.seen.is_new(counter)
        {
            return false;
        }
        out.extend_from_slice(sealed);
        let opened = self.aead.decrypt_in_place_detached(
            GenericArray::from_slice(&nonce(counter)),
            header,
            out,
            GenericArray::from_slice(tag),
        );
        if opened.is_err() {
            out.clear();
            return false;
        }
        // Only now: a forged counter must not move the window.
        self.seen.add(counter);
        true
    }
}

/// Which counters have come, as far back as [`WINDOW`].
struct ReplayWindow {
    newest: u64,
    /// Bit `n`: the counter `newest - n` has come.
    bits: u128,
}

impl Default for ReplayWindow {
    /// The counter 0, which no datagram has, counts as seen.
    fn default() -> Self {
        ReplayWindow { newest: 0, bits: 1 }
    }
}

impl ReplayWindow {
    fn is_new(&self, counter: u64) -> bool {
        if counter > self.newest {
            return true;
        }
        let behind = self.newest - counter;
        behind < WINDOW && self.bits & 1 << behind == 0
    }

    fn add(&mut self, counter: u64) {
        if counter > self.newest {
            let ahead = counter - self.newest;
            self.bits = if ahead < WINDOW {
                self.bits << ahead
            } else {
                0
            };
            self.newest = counter;
        }
        let behind = self.newest - counter;
        if behind < WINDOW {
            self.bits |= 1 << behind;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 16] = [7; 16];

    fn sealed(sealer: &mut Sealer, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        assert!(sealer.seal(payload, &mut out));
        out
    }

    /// The protocol's own examples, which every program that speaks it is tested with.
    #[test]
    fn the_examples_of_the_protocol_come_out() {
        let bytes = |text: &serde_json::Value| -> Vec<u8> {
            let text = text.as_str().expect("a text");
            (0..text.len() / 2)
                .map(|at| u8::from_str_radix(&text[2 * at..2 * at + 2], 16).expect("hex"))
                .collect()
        };
        let all: serde_json::Value =
            serde_json::from_str(include_str!("../tests/vectors.json")).expect("the examples");
        let examples = all["datagrams"].as_object().expect("datagrams");
        assert_eq!(examples.len(), 3);
        for (name, example) in examples {
            let key: [u8; 16] = bytes(&example["key"]).try_into().expect("a key");
            let session = example["session"].as_u64().expect("a session");
            let session = u32::try_from(session).expect("a session");
            let counter = example["counter"].as_u64().expect("a counter");
            let payload = bytes(&example["payload"]);
            let datagram = bytes(&example["datagram"]);
            let mut sealer = Sealer::starting_after(&key, session, counter - 1);
            assert_eq!(sealed(&mut sealer, &payload), datagram, "{name}");
            let mut out = Vec::new();
            assert!(Opener::new(&key, session).open(&datagram, &mut out));
            assert_eq!(out, payload, "{name}");
        }
    }

    #[test]
    fn a_datagram_comes_back_and_only_once() {
        let mut sealer = Sealer::new(&KEY, 5);
        let mut opener = Opener::new(&KEY, 5);
        let mut out = Vec::new();
        let first = sealed(&mut sealer, b"one");
        let empty = sealed(&mut sealer, b"");
        let longest = sealed(&mut sealer, &[9; MAX_PAYLOAD]);
        assert_eq!(longest.len(), MAX_DATAGRAM);
        assert_eq!(MAX_DATAGRAM, 1200);
        for (datagram, payload) in [
            (&longest, &[9; MAX_PAYLOAD][..]),
            (&first, b"one"),
            (&empty, b""),
        ] {
            assert!(opener.open(datagram, &mut out));
            assert_eq!(out, payload);
            assert!(!opener.open(datagram, &mut out), "seen before");
            assert!(out.is_empty());
        }
        assert!(!sealer.seal(&[0; MAX_PAYLOAD + 1], &mut out));
        assert!(out.is_empty());
    }

    #[test]
    fn anything_changed_is_dropped() {
        let mut out = Vec::new();
        let good = sealed(&mut Sealer::new(&KEY, 5), b"hello");
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 1;
            let mut opener = Opener::new(&KEY, 5);
            assert!(!opener.open(&bad, &mut out), "byte {at}");
            assert!(opener.open(&good, &mut out), "after a bad byte {at}");
        }
        for length in 0..good.len() {
            assert!(!Opener::new(&KEY, 5).open(&good[..length], &mut out));
        }
        assert!(!Opener::new(&[8; 16], 5).open(&good, &mut out), "key");
        assert!(!Opener::new(&KEY, 6).open(&good, &mut out), "session");
        assert!(!Opener::new(&KEY, 5).open(&[0xAE; 2000], &mut out));
    }

    #[test]
    fn the_window_takes_what_is_less_than_128_behind() {
        let mut window = ReplayWindow::default();
        assert!(!window.is_new(0));
        window.add(1000);
        assert!(!window.is_new(1000));
        assert!(window.is_new(1000 - 127));
        assert!(!window.is_new(1000 - 128), "exactly 128 behind");
        window.add(1000 - 127);
        assert!(!window.is_new(1000 - 127));
        window.add(1001);
        assert!(!window.is_new(1000));
        assert!(!window.is_new(1000 - 127), "128 behind now");
        assert!(window.is_new(999));
        window.add(1001 + 128);
        assert!(window.is_new(1002));
        assert!(!window.is_new(1001));
        window.add(u64::MAX);
        assert!(!window.is_new(u64::MAX));
        assert!(window.is_new(u64::MAX - 127));
        assert!(!window.is_new(1130));
    }

    #[test]
    fn the_window_agrees_with_a_list_of_everything() {
        let mut window = ReplayWindow::default();
        let mut all = std::collections::HashSet::from([0]);
        let mut newest = 0u64;
        let mut state = 1u64;
        for _ in 0..20_000 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let step = (state >> 40) % 300;
            let counter = (newest + 20).saturating_sub(step);
            let expected = !all.contains(&counter) && (counter > newest || newest - counter < 128);
            assert_eq!(window.is_new(counter), expected, "{counter} of {newest}");
            if expected {
                window.add(counter);
                all.insert(counter);
                newest = newest.max(counter);
            }
        }
    }
}
