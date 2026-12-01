//! mc-zlib against the JDK's own deflate.
//!
//! `javaref/JavaDeflaterRef.java` (run by `javaref/generate-java-deflater.ps1`) builds every input
//! with a seeded generator, compresses it with `java.util.zip` the two ways the game does (the
//! deflate data of a `GZIPOutputStream` member, and 1.8.9's `NettyCompressionEncoder` loop on a
//! reused `Deflater`), and records the lengths and SHA-256 digests (and the bytes of short
//! outputs) in `javaref/java_deflater_ref.txt`. This test rebuilds each input with the same
//! generator, checks it is the same input (its digest), and compresses it here: every stream must
//! be Java's, byte for byte.

use mc_zlib::{Deflater, Format};
use sha2::{Digest, Sha256};

const REFERENCE: &str = include_str!("../javaref/java_deflater_ref.txt");

/// `JavaDeflaterRef.WORDS`, split on single spaces.
const WORDS: &str = "the a of and to in is it you that he was for on are with as his they be at \
    one have this from or had by hot word but what some we can out other were all there when up \
    use your how said an each she which do their time if will way about many then them write \
    would like so these her long make thing see him two has look more day could go come did \
    number sound no most people my over know water than call first who may down side been now \
    find diamond sword enchanted golden apple obsidian redstone Steve Alex \u{a7}c \u{e9}t\u{e9}";

/// `JavaDeflaterRef.Rng`: splitmix64.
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

fn add_word(out: &mut Vec<u8>, rng: &mut Rng, words: &[&str]) {
    out.extend_from_slice(words[rng.below(words.len())].as_bytes());
    out.push(b' ');
}

/// `JavaDeflaterRef.input`.
fn input(kind: &str, n: usize, seed: u64, words: &[&str]) -> Vec<u8> {
    let mut rng = Rng(seed);
    let mut out = Vec::new();
    let (name, arg) = kind.split_once(':').unwrap_or((kind, ""));
    match name {
        "zeros" => return vec![0; n],
        "random" => {
            while out.len() < n {
                out.push(rng.next() as u8);
            }
        }
        "text" => {
            while out.len() < n {
                add_word(&mut out, &mut rng, words);
            }
        }
        "period" => {
            let p: usize = arg.parse().unwrap();
            let unit: Vec<u8> = (0..p).map(|_| rng.next() as u8).collect();
            while out.len() < n {
                out.push(unit[out.len() % p]);
            }
        }
        "skewed" => {
            let k: usize = arg.parse().unwrap();
            let table: Vec<u8> = (0..k).map(|_| rng.next() as u8).collect();
            while out.len() < n {
                out.push(table[(rng.next().trailing_zeros() as usize).min(k - 1)]);
            }
        }
        "mixed" => {
            while out.len() < n {
                let r = rng.below(10);
                if r < 3 {
                    for _ in 0..1 + rng.below(500) {
                        out.push(rng.next() as u8);
                    }
                } else if r < 6 && !out.is_empty() {
                    let start = rng.below(out.len());
                    for i in 0..3 + rng.below(598) {
                        out.push(out[start + i]);
                    }
                } else {
                    for _ in 0..1 + rng.below(80) {
                        add_word(&mut out, &mut rng, words);
                    }
                }
            }
        }
        other => panic!("unknown generator {other}"),
    }
    out.truncate(n);
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

#[test]
fn every_stream_is_the_jdks() {
    let words: Vec<&str> = WORDS.split(' ').collect();
    let mut raw = Deflater::new(Format::Raw).unwrap();
    let mut zlib = Deflater::new(Format::Zlib).unwrap();
    let rows: Vec<&str> = REFERENCE.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(rows.len(), 13 * 33, "every generator at every length");
    for (index, row) in rows.iter().enumerate() {
        let cells: Vec<&str> = row.split('\t').collect();
        assert_eq!(cells.len(), 9, "{row}");
        let name = cells[0];
        let len: usize = cells[1].parse().unwrap();
        let (kind, _) = name.rsplit_once('-').unwrap();
        // JavaDeflaterRef seeds its cases 1, 2, 3, ... in file order.
        let data = input(kind, len, index as u64 + 1, &words);
        assert_eq!(
            sha256(&data),
            cells[2],
            "{name}: this generator no longer builds JavaDeflaterRef's input"
        );
        let streams = [
            ("raw", &mut raw, cells[3], cells[4], cells[7]),
            ("zlib", &mut zlib, cells[5], cells[6], cells[8]),
        ];
        for (what, deflater, java_len, java_sha, java_hex) in streams {
            let mut ours = Vec::new();
            deflater.compress_to_vec(&data, &mut ours).unwrap();
            if java_hex != "-" {
                assert_eq!(hex(&ours), java_hex, "{name}: {what} stream");
            }
            assert_eq!(ours.len().to_string(), java_len, "{name}: {what} length");
            assert_eq!(sha256(&ours), java_sha, "{name}: {what} stream");
        }
    }
}
