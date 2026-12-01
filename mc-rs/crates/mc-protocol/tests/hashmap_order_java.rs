//! `nbt_order::java_hash_map_order` against the JDK's own `java.util.HashMap`, on key sets made to
//! collide: tree buckets, trees that grow, split and turn back into lists, and trees ordered by
//! UTF-16 code units.
//!
//! `javaref/HashMapOrderRef.java` (run by `javaref/generate-hashmap-order.ps1` on a JDK 8) builds
//! each case's keys with a seeded generator, puts them into a `HashMap` and records the order it
//! iterates them in. This test rebuilds the same keys (checking their count and CRC-32 first) and
//! compares the order.

use std::collections::HashSet;

use flate2::Crc;
use mc_protocol::nbt_order::java_hash_map_order;

const REFERENCE: &str = include_str!("../javaref/hashmap_order_ref.txt");

/// `HashMapOrderRef.Rng`: splitmix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// `Long.remainderUnsigned(next(), n)`.
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Java's `HashMap.hash` of a `String`.
fn spread(key: &str) -> i32 {
    let h = key.encode_utf16().fold(0i32, |h, unit| {
        h.wrapping_mul(31).wrapping_add(i32::from(unit))
    });
    h ^ ((h as u32) >> 16) as i32
}

fn shuffle(keys: &mut [String], rng: &mut Rng) {
    for j in (1..keys.len()).rev() {
        let k = rng.below(j + 1);
        keys.swap(j, k);
    }
}

/// `count` keys `{prefix}{j}` (j = 0, 1, ...) whose spread hash has `target` under `mask`.
fn colliders(keys: &mut Vec<String>, prefix: &str, mask: i32, target: i32, count: usize) {
    let mut found = 0;
    for j in 0.. {
        if found == count {
            break;
        }
        let key = format!("{prefix}{j}");
        if spread(&key) & mask == target {
            keys.push(key);
            found += 1;
        }
    }
}

/// Fillers `f{n}` (n random, skipping keys already there) until there are `total` keys.
fn fill(keys: &mut Vec<String>, rng: &mut Rng, total: usize) {
    let mut seen: HashSet<String> = keys.iter().cloned().collect();
    while keys.len() < total {
        let key = format!("f{}", rng.below(1_000_000));
        if seen.insert(key.clone()) {
            keys.push(key);
        }
    }
}

/// Every concatenation of `blocks` blocks `a` or `b`, in counting order (block i = bit i).
fn same_hash(a: &str, b: &str, blocks: usize) -> Vec<String> {
    (0..1u32 << blocks)
        .map(|bits| {
            (0..blocks)
                .map(|i| if bits >> i & 1 == 0 { a } else { b })
                .collect()
        })
        .collect()
}

/// `HashMapOrderRef.keysFor`, the random calls in the same order.
fn keys_for(index: u64, family: &str) -> Vec<String> {
    let mut rng = Rng(0x5EED_0000 + index);
    let mut keys = Vec::new();
    match family {
        "bucket" => {
            let mask = if rng.below(2) == 0 { 63 } else { 127 };
            let target = rng.below(mask + 1);
            let count = 9 + rng.below(32);
            let prefix = format!("c{}_", rng.below(1000));
            colliders(&mut keys, &prefix, mask as i32, target as i32, count);
            let total = count + 5 + rng.below(31);
            fill(&mut keys, &mut rng, total);
        }
        "samehash" | "samehash_utf16" => {
            let blocks = 4 + rng.below(2);
            let mut same = if family == "samehash" {
                same_hash("Aa", "BB", blocks)
            } else {
                // U+E000 U+0854 and U+5B000 (UTF-16 D92C DC00) share a hash code, and their order
                // in UTF-16 is the opposite of their order in UTF-8.
                same_hash("\u{E000}\u{854}", "\u{5B000}", blocks)
            };
            shuffle(&mut same, &mut rng);
            let take = 9 + rng.below(same.len() - 8);
            keys.extend_from_slice(&same[..take]);
            let total = take + rng.below(41);
            fill(&mut keys, &mut rng, total);
        }
        "split" => {
            let target = rng.below(64);
            let count = 12 + rng.below(25);
            let prefix = format!("s{}_", rng.below(1000));
            colliders(&mut keys, &prefix, 63, target as i32, count);
            let total = 49 + rng.below(48);
            fill(&mut keys, &mut rng, total);
        }
        other => panic!("unknown family {other}"),
    }
    shuffle(&mut keys, &mut rng);
    keys
}

#[test]
fn every_order_is_the_jdk_hashmaps() {
    let (mut cases, mut differ) = (0, Vec::new());
    for row in REFERENCE.lines().filter(|l| !l.starts_with('#')) {
        let cells: Vec<&str> = row.split('\t').collect();
        assert_eq!(cells.len(), 5, "{row}");
        let (family, index) = cells[0].rsplit_once('-').expect("family-index");
        let keys = keys_for(index.parse().expect("index"), family);
        let mut crc = Crc::new();
        for key in &keys {
            crc.update(key.as_bytes());
            crc.update(b"\n");
        }
        assert_eq!(
            (keys.len().to_string(), format!("{:08x}", crc.sum())),
            (cells[1].to_owned(), cells[2].to_owned()),
            "{}: this generator no longer builds HashMapOrderRef's keys",
            cells[0]
        );
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        let ours: Vec<String> = java_hash_map_order(&keys)
            .iter()
            .map(usize::to_string)
            .collect();
        if ours.join(",") != cells[3] {
            differ.push(format!("{} ({})", cells[0], cells[4]));
        }
        cases += 1;
    }
    assert_eq!(cases, 320);
    assert!(
        differ.is_empty(),
        "{} of {cases} orders are not the JDK's: {differ:#?}",
        differ.len()
    );
}
