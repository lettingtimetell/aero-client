//! 1.8.9's outbound compression against the real `NettyCompressionEncoder`.
//!
//! `javaref/CompressionRef18.java` (run by `javaref/generate-compression18.ps1`) hands serverbound
//! packet frames built by the real 1.8.9 packet classes, and a few byte patterns, to the real
//! `NettyCompressionEncoder` at thresholds 256, 64 and 0, one encoder per threshold as on a
//! connection, and records what it writes. The codec must write the same bytes: the VarInt
//! header, the payload itself below the threshold, and above it the zlib stream vanilla's
//! `Deflater` writes, byte for byte.

use std::collections::BTreeMap;

use bytes::BytesMut;
use mc_protocol::compress::CompressionCodec;

const REFERENCE: &str = include_str!("../javaref/compression18_ref.txt");

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("hex"))
        .collect()
}

#[test]
fn every_frame_is_the_one_vanilla_writes() {
    let mut codecs: BTreeMap<usize, CompressionCodec> = BTreeMap::new();
    let mut checked = 0;
    for row in REFERENCE.lines().filter(|l| !l.starts_with('#')) {
        let cells: Vec<&str> = row.split('\t').collect();
        assert_eq!(cells.len(), 5, "{row}");
        let name = cells[0];
        let threshold: usize = cells[1].parse().unwrap();
        let payload = unhex(cells[2]);
        let codec = codecs
            .entry(threshold)
            .or_insert_with(|| CompressionCodec::with_threshold(threshold));
        let mut ours = BytesMut::new();
        codec.encode(&payload, &mut ours).unwrap();
        assert_eq!(hex(&ours), cells[3], "{name} at threshold {threshold}");
        assert_eq!(
            &codec.decode(&unhex(cells[3])).unwrap()[..],
            &payload[..],
            "{name} at threshold {threshold}: vanilla's frame reads back"
        );
        checked += 1;
    }
    assert_eq!(checked, 18, "every frame CompressionRef18 writes");
}
