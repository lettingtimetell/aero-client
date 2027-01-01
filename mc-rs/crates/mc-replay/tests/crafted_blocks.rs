//! What opening a replay costs is bounded by the file's size: its index lists every block once and
//! in order, and its blocks unpack to no more than a real recording's do.

use mc_replay::{markers_in, read_info, Reader, RecordStore, ReplayError, ReplayMeta};

/// Payloads of at least this many bytes stay in the file, as in the viewer.
const IN_FILE: usize = 1024;
/// The packet stream's and the marker stream's bit in a block's stream mask.
const PACKETS: u16 = 1;
const MARKERS: u16 = 8;

fn header(meta: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"AEROREPL");
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    out.extend_from_slice(meta.as_bytes());
    out.extend_from_slice(&crc32fast::hash(meta.as_bytes()).to_le_bytes());
    out
}

/// A block at time 0 with one packet of `payload` zeros.
fn block(payload: usize, streams: u16) -> Vec<u8> {
    // Time delta 0, tag 0 (a packet), the length as a varint, the bytes.
    let mut raw = vec![0, 0];
    let mut left = payload;
    while left >= 0x80 {
        raw.push(left as u8 | 0x80);
        left >>= 7;
    }
    raw.push(left as u8);
    raw.resize(raw.len() + payload, 0);
    let stored = zstd::bulk::compress(&raw, 3).expect("compress");
    let mut out = Vec::new();
    out.extend_from_slice(b"ARBK");
    out.extend_from_slice(&(stored.len() as u32).to_le_bytes());
    out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    out.extend_from_slice(&[1, 0]);
    out.extend_from_slice(&streams.to_le_bytes());
    out.extend_from_slice(&crc32fast::hash(&stored).to_le_bytes());
    let crc = crc32fast::hash(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&stored);
    out
}

/// The index entry of the block that `block` is, at `offset`.
fn entry(block: &[u8], offset: usize) -> Vec<u8> {
    let mut out = (offset as u64).to_le_bytes().to_vec();
    out.extend_from_slice(&block[4..36]);
    out
}

fn footer(at: usize, entries: &[Vec<u8>], meta: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"ARIX");
    body.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    body.extend(entries.iter().flatten());
    body.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    body.extend_from_slice(meta.as_bytes());
    let crc = crc32fast::hash(&body);
    body.extend_from_slice(&crc.to_le_bytes());
    body.extend_from_slice(&(at as u64).to_le_bytes());
    body.extend_from_slice(b"AEROEND1");
    body
}

/// A finished file with `blocks`, whose index is `listed`: the number of the block of each entry.
fn file(blocks: &[Vec<u8>], listed: &[usize]) -> Vec<u8> {
    let meta = ReplayMeta::default().to_json();
    let mut out = header(&meta);
    let mut entries = Vec::new();
    for block in blocks {
        entries.push(entry(block, out.len()));
        out.extend_from_slice(block);
    }
    let listed: Vec<_> = listed.iter().map(|&block| entries[block].clone()).collect();
    let at = out.len();
    out.extend(footer(at, &listed, &meta));
    out
}

/// The index names the file's blocks in their order. One that names a block again, or an earlier
/// one after a later one, is damaged, and the blocks themselves are read instead.
#[test]
fn an_index_lists_every_block_once() {
    let blocks = [block(3000, PACKETS), block(2000, PACKETS)];
    let good = Reader::from_bytes(file(&blocks, &[0, 1])).expect("a good file");
    assert_eq!((good.blocks().len(), good.recovered()), (2, false));

    let folder = tempfile::tempdir().expect("a folder");
    let path = folder.path().join("a.aeroreplay");
    for listed in [vec![0; 10_000], vec![0, 1, 0], vec![1, 0]] {
        let bytes = file(&blocks, &listed);
        std::fs::write(&path, &bytes).expect("written");
        let reader = Reader::from_bytes(bytes).expect("a readable file");
        assert_eq!(reader.blocks().len(), 2, "{} entries", listed.len());
        assert!(reader.recovered());
        let info = read_info(&path).expect("readable");
        assert!(info.recovered, "the library reads the same");
        let records = RecordStore::read_all_in_file(reader, IN_FILE).expect("records");
        assert_eq!(records.len(), 2);
    }
}

/// Records left in the file cost next to nothing to hold, but unpacking them takes time: a file
/// whose blocks unpack to far more than a recording's do is refused before any of it is done.
#[test]
fn blocks_that_unpack_to_gigabytes_are_refused() {
    let large = block(60 << 20, PACKETS | MARKERS);
    let blocks = vec![large; 200];
    let listed: Vec<usize> = (0..blocks.len()).collect();
    let bytes = file(&blocks, &listed);
    assert!(bytes.len() < 1 << 20, "a small file: {} bytes", bytes.len());
    let open = || Reader::from_bytes(bytes.clone()).expect("a well-formed file");

    let begun = std::time::Instant::now();
    let whole = RecordStore::read_all(&open()).map(|store| store.len());
    let in_file = RecordStore::read_all_in_file(open(), IN_FILE).map(|store| store.len());
    println!("opened in {:?}", begun.elapsed());
    for opened in [whole, in_file] {
        let refused = matches!(opened, Err(ReplayError::TooLarge(_)));
        assert!(refused, "{opened:?}");
    }

    // Looking for the markers of a file that a crash cut happens by itself: it stops as early.
    let begun = std::time::Instant::now();
    assert!(markers_in(&open()).is_empty());
    println!("looked for markers in {:?}", begun.elapsed());
}
