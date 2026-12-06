//! Reading the Linux release archive, a gzip-compressed tar, one entry at a time and strictly.
//!
//! The archive's bytes are verified before this runs (their SHA-256, and their signature when the
//! build has a key), so this guards against a bad package as much as an attack, like the zip
//! side of [`crate::stage`]. No tar crate is used: the format is small, and reading it here keeps
//! every rule in view. What is accepted:
//!
//! - headers in the POSIX `ustar` or the GNU layout (what GNU tar writes by default, as
//!   `packaging/linux/build-aero.sh` does), each with a correct checksum;
//! - regular files (`0`) and folders (`5`) only; links, devices, FIFOs and every other type are
//!   refused;
//! - a name from the header (with the POSIX `prefix` field), or from a GNU long-name record (`L`)
//!   or a pax header's `path` (`x`) right before the entry; a pax header's `size` too; pax global
//!   headers (`g`) are read and ignored;
//! - sizes in octal (the base-256 form is only for files far over every limit);
//! - the end: two zero blocks, then nothing but zero bytes (the tar program's padding), then the
//!   end of the gzip stream, whose checksum flate2 checks as it ends.
//!
//! Names are returned as they are: [`crate::stage`] checks them.

use std::io::{self, Read};

use crate::error::UpdateError;

/// A tar block.
const BLOCK: usize = 512;
/// The longest GNU long name or pax header read.
const MAX_META_BYTES: u64 = 64 * 1024;
/// The most zero padding read after the end marker (GNU tar pads to 10 KiB records).
const MAX_TRAILING_BYTES: u64 = 1024 * 1024;

fn refuse(message: impl Into<String>) -> UpdateError {
    UpdateError::Archive(message.into())
}

fn read_error(error: &io::Error) -> UpdateError {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        refuse("the archive ends early")
    } else {
        refuse(format!("reading the archive: {error}"))
    }
}

/// What an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A regular file.
    File,
    /// A folder.
    Dir,
}

/// One file or folder of the archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// Its name in the archive, `/`-separated (a folder's may end in `/`).
    pub name: String,
    /// File or folder.
    pub kind: Kind,
    /// Its permission bits (`0o755`, `0o644`...).
    pub mode: u32,
    /// The file's length (0 for a folder).
    pub size: u64,
}

/// A tar stream read entry by entry.
pub(crate) struct TarReader<R> {
    inner: R,
    /// Bytes of the current entry's data not read yet.
    remaining: u64,
    /// The zero bytes after the current entry's data, up to the next block.
    padding: u64,
    /// Headers read so far, of every kind.
    headers: usize,
}

/// Bytes to the next block boundary after `size` bytes.
fn padding_after(size: u64) -> u64 {
    (BLOCK as u64 - size % BLOCK as u64) % BLOCK as u64
}

/// A numeric field: octal digits, optionally after spaces and before a NUL or space.
fn octal(field: &[u8], what: &str) -> Result<u64, UpdateError> {
    if field.first().is_some_and(|byte| byte & 0x80 != 0) {
        return Err(refuse(format!("the {what} is in base-256 (far too large)")));
    }
    let start = field
        .iter()
        .position(|&byte| byte != b' ')
        .unwrap_or(field.len());
    let digits = field[start..]
        .iter()
        .take_while(|byte| (b'0'..=b'7').contains(*byte))
        .count();
    let end = start + digits;
    if digits == 0 || !field[end..].iter().all(|&byte| byte == 0 || byte == b' ') {
        return Err(refuse(format!("the {what} is not an octal number")));
    }
    field[start..end].iter().try_fold(0_u64, |value, &digit| {
        value
            .checked_mul(8)
            .map(|value| value + u64::from(digit - b'0'))
            .ok_or_else(|| refuse(format!("the {what} is too large")))
    })
}

/// The text of a NUL-terminated field.
fn field_text(field: &[u8]) -> Result<String, UpdateError> {
    let end = field
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(field.len());
    String::from_utf8(field[..end].to_vec()).map_err(|_| refuse("a name that is not UTF-8"))
}

/// Whether `header`'s checksum is right: the sum of its bytes with the checksum field read as
/// spaces, unsigned (POSIX) or signed (some old tar programs).
fn checksum_ok(header: &[u8; BLOCK]) -> Result<bool, UpdateError> {
    let stored = octal(&header[148..156], "header checksum")?;
    let (mut unsigned, mut signed) = (0_u64, 0_i64);
    for (index, &byte) in header.iter().enumerate() {
        let byte = if (148..156).contains(&index) {
            b' '
        } else {
            byte
        };
        unsigned += u64::from(byte);
        signed += i64::from(byte as i8);
    }
    Ok(stored == unsigned || i64::try_from(stored).is_ok_and(|stored| stored == signed))
}

/// The `path` and `size` of a pax extended header's records (`"<length> <key>=<value>\n"`);
/// other keys are ignored.
fn pax_records(data: &[u8]) -> Result<(Option<String>, Option<u64>), UpdateError> {
    let bad = || refuse("a malformed pax header");
    let (mut path, mut size) = (None, None);
    let mut rest = data;
    while !rest.is_empty() {
        let space = rest.iter().position(|&byte| byte == b' ').ok_or_else(bad)?;
        let length: usize = std::str::from_utf8(&rest[..space])
            .ok()
            .filter(|text| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|text| text.parse().ok())
            .ok_or_else(bad)?;
        if length <= space + 1 || length > rest.len() || rest[length - 1] != b'\n' {
            return Err(bad());
        }
        let record = &rest[space + 1..length - 1];
        let equals = record
            .iter()
            .position(|&byte| byte == b'=')
            .ok_or_else(bad)?;
        let (key, value) = (&record[..equals], &record[equals + 1..]);
        match key {
            b"path" => {
                path = Some(String::from_utf8(value.to_vec()).map_err(|_| bad())?);
            }
            b"size" => {
                let text = std::str::from_utf8(value).map_err(|_| bad())?;
                if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(bad());
                }
                size = Some(text.parse().map_err(|_| bad())?);
            }
            _ => {}
        }
        rest = &rest[length..];
    }
    Ok((path, size))
}

impl<R: Read> TarReader<R> {
    /// A reader of the tar stream `inner` (already decompressed).
    pub(crate) fn new(inner: R) -> TarReader<R> {
        TarReader {
            inner,
            remaining: 0,
            padding: 0,
            headers: 0,
        }
    }

    fn read_block(&mut self) -> Result<[u8; BLOCK], UpdateError> {
        let mut block = [0_u8; BLOCK];
        self.inner
            .read_exact(&mut block)
            .map_err(|error| read_error(&error))?;
        Ok(block)
    }

    /// Read and drop `count` bytes.
    fn skip(&mut self, count: u64) -> Result<(), UpdateError> {
        let copied = io::copy(&mut (&mut self.inner).take(count), &mut io::sink())
            .map_err(|error| read_error(&error))?;
        if copied == count {
            Ok(())
        } else {
            Err(refuse("the archive ends early"))
        }
    }

    /// A metadata record's data (a GNU long name, a pax header), at most [`MAX_META_BYTES`].
    fn read_meta(&mut self, size: u64) -> Result<Vec<u8>, UpdateError> {
        if size > MAX_META_BYTES {
            return Err(refuse("an oversized long name or pax header"));
        }
        let mut data = Vec::new();
        (&mut self.inner)
            .take(size)
            .read_to_end(&mut data)
            .map_err(|error| read_error(&error))?;
        if data.len() as u64 != size {
            return Err(refuse("the archive ends early"));
        }
        self.skip(padding_after(size))?;
        Ok(data)
    }

    /// The next file or folder, or `None` at the archive's end. Whatever is left of the previous
    /// entry's data is skipped first. More than `max_headers` headers (of any kind) is an error.
    pub(crate) fn next_entry(&mut self, max_headers: usize) -> Result<Option<Entry>, UpdateError> {
        let rest = self.remaining + self.padding;
        self.remaining = 0;
        self.padding = 0;
        self.skip(rest)?;
        let (mut long_name, mut pax_path, mut pax_size) = (None, None, None);
        loop {
            let header = self.read_block()?;
            if header.iter().all(|&byte| byte == 0) {
                if self.read_block()?.iter().any(|&byte| byte != 0) {
                    return Err(refuse("a lone zero block inside the archive"));
                }
                if long_name.is_some() || pax_path.is_some() || pax_size.is_some() {
                    return Err(refuse("a long name or pax header for no entry"));
                }
                return Ok(None);
            }
            self.headers += 1;
            if self.headers > max_headers {
                return Err(refuse("too many entries"));
            }
            if !checksum_ok(&header)? {
                return Err(refuse("a header's checksum is wrong"));
            }
            let posix = &header[257..263] == b"ustar\0" && &header[263..265] == b"00";
            let gnu = &header[257..265] == b"ustar  \0";
            if !posix && !gnu {
                return Err(refuse("not a ustar or GNU tar archive"));
            }
            let typeflag = header[156];
            let header_size = octal(&header[124..136], "size")?;
            match typeflag {
                b'L' => {
                    let data = self.read_meta(header_size)?;
                    let end = data
                        .iter()
                        .position(|&byte| byte == 0)
                        .unwrap_or(data.len());
                    long_name = Some(
                        String::from_utf8(data[..end].to_vec())
                            .map_err(|_| refuse("a long name that is not UTF-8"))?,
                    );
                }
                b'x' => {
                    let data = self.read_meta(header_size)?;
                    let (path, size) = pax_records(&data)?;
                    pax_path = path.or(pax_path);
                    pax_size = size.or(pax_size);
                }
                b'g' => {
                    self.read_meta(header_size)?;
                }
                b'0' | 0 | b'5' => {
                    let name = match (pax_path.take(), long_name.take()) {
                        (Some(name), _) | (None, Some(name)) => name,
                        (None, None) => {
                            let name = field_text(&header[..100])?;
                            let prefix = if posix {
                                field_text(&header[345..500])?
                            } else {
                                String::new()
                            };
                            if prefix.is_empty() {
                                name
                            } else {
                                format!("{prefix}/{name}")
                            }
                        }
                    };
                    let size = pax_size.take().unwrap_or(header_size);
                    let mode = u32::try_from(octal(&header[100..108], "mode")? & 0o7777)
                        .map_err(|_| refuse("the mode is too large"))?;
                    let kind = if typeflag == b'5' {
                        Kind::Dir
                    } else {
                        Kind::File
                    };
                    if kind == Kind::Dir && size != 0 {
                        return Err(refuse("a folder with data"));
                    }
                    if kind == Kind::File && name.ends_with('/') {
                        return Err(refuse("a file whose name ends in /"));
                    }
                    self.remaining = size;
                    self.padding = padding_after(size);
                    return Ok(Some(Entry {
                        name,
                        kind,
                        mode,
                        size,
                    }));
                }
                b'1' | b'2' | b'K' => return Err(refuse("a link in the release")),
                _ => return Err(refuse("an entry that is not a file or folder")),
            }
        }
    }

    /// The current entry's data: at most its size; ending sooner is an error.
    pub(crate) fn data(&mut self) -> Data<'_, R> {
        Data { tar: self }
    }

    /// After [`TarReader::next_entry`] returned `None`: only zero bytes may follow, and the
    /// stream must end (for a gzip stream, its checksum is checked as it ends).
    pub(crate) fn finish(mut self) -> Result<(), UpdateError> {
        let mut buffer = [0_u8; 8192];
        let mut read_total = 0_u64;
        loop {
            let read = self
                .inner
                .read(&mut buffer)
                .map_err(|error| read_error(&error))?;
            if read == 0 {
                return Ok(());
            }
            read_total += read as u64;
            if read_total > MAX_TRAILING_BYTES || buffer[..read].iter().any(|&byte| byte != 0) {
                return Err(refuse("data after the end of the archive"));
            }
        }
    }
}

/// [`TarReader::data`].
pub(crate) struct Data<'a, R> {
    tar: &'a mut TarReader<R>,
}

impl<R: Read> Read for Data<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let wanted = buffer
            .len()
            .min(usize::try_from(self.tar.remaining).unwrap_or(usize::MAX));
        if wanted == 0 {
            return Ok(0);
        }
        let read = self.tar.inner.read(&mut buffer[..wanted])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the archive ends inside a file",
            ));
        }
        self.tar.remaining -= read as u64;
        Ok(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{tar_bytes, tar_header, TarItem};

    fn entries(tar: &[u8]) -> Result<Vec<(Entry, Vec<u8>)>, UpdateError> {
        let mut reader = TarReader::new(tar);
        let mut out = Vec::new();
        while let Some(entry) = reader.next_entry(100)? {
            let mut data = Vec::new();
            reader
                .data()
                .read_to_end(&mut data)
                .map_err(|error| read_error(&error))?;
            out.push((entry, data));
        }
        reader.finish()?;
        Ok(out)
    }

    #[test]
    fn files_and_folders_are_read_with_their_modes_in_both_layouts() {
        for gnu in [false, true] {
            let tar = tar_bytes(
                &[
                    TarItem::Dir("top/".to_owned()),
                    TarItem::File("top/run".to_owned(), b"#!/bin/sh\n".to_vec(), 0o755),
                    TarItem::File("top/empty".to_owned(), Vec::new(), 0o644),
                    TarItem::File("top/big".to_owned(), vec![7; 1500], 0o644),
                ],
                gnu,
            );
            let read = entries(&tar).expect("a good archive");
            let summary: Vec<(String, Kind, u32, u64)> = read
                .iter()
                .map(|(entry, _)| (entry.name.clone(), entry.kind, entry.mode, entry.size))
                .collect();
            assert_eq!(
                summary,
                [
                    ("top/".to_owned(), Kind::Dir, 0o755, 0),
                    ("top/run".to_owned(), Kind::File, 0o755, 10),
                    ("top/empty".to_owned(), Kind::File, 0o644, 0),
                    ("top/big".to_owned(), Kind::File, 0o644, 1500),
                ],
                "gnu {gnu}"
            );
            assert_eq!(read[1].1, b"#!/bin/sh\n");
            assert_eq!(read[3].1, vec![7; 1500]);
        }
    }

    #[test]
    fn unread_data_is_skipped_and_long_names_come_from_l_and_pax_records() {
        let long = format!("top/{}/file.txt", "d".repeat(120));
        let tar = tar_bytes(
            &[
                TarItem::File("top/skipped".to_owned(), vec![1; 700], 0o644),
                TarItem::LongName(long.clone()),
                TarItem::File("ignored-short-name".to_owned(), b"one".to_vec(), 0o644),
                TarItem::Pax(vec![
                    ("path".to_owned(), "top/from-pax".to_owned()),
                    ("mtime".to_owned(), "1700000000.5".to_owned()),
                ]),
                TarItem::File("ignored-too".to_owned(), b"two".to_vec(), 0o600),
                TarItem::Global(vec![("comment".to_owned(), "made by a test".to_owned())]),
                TarItem::File("top/last".to_owned(), b"three".to_vec(), 0o644),
            ],
            true,
        );
        let mut reader = TarReader::new(tar.as_slice());
        let first = reader.next_entry(100).unwrap().unwrap();
        assert_eq!(first.name, "top/skipped");
        // Its data is never read: the next call skips it.
        let second = reader.next_entry(100).unwrap().unwrap();
        assert_eq!(second.name, long);
        let mut data = String::new();
        reader.data().read_to_string(&mut data).unwrap();
        assert_eq!(data, "one");
        assert_eq!(
            reader.next_entry(100).unwrap().unwrap().name,
            "top/from-pax"
        );
        assert_eq!(reader.next_entry(100).unwrap().unwrap().name, "top/last");
        assert_eq!(reader.next_entry(100).unwrap(), None);
        reader.finish().expect("only padding after the end");
    }

    #[test]
    fn the_posix_prefix_field_extends_the_name() {
        let mut header = tar_header("file.txt", 3, 0o644, b'0', "", false);
        header[345..348].copy_from_slice(b"a/b");
        let header = crate::tests::with_checksum(header);
        let mut tar = header.to_vec();
        tar.extend_from_slice(b"abc");
        tar.resize(BLOCK * 2, 0);
        tar.extend_from_slice(&[0; BLOCK * 2]);
        let read = entries(&tar).unwrap();
        assert_eq!(read[0].0.name, "a/b/file.txt");
        assert_eq!(read[0].1, b"abc");
    }

    #[test]
    fn links_devices_and_other_types_are_refused() {
        for (typeflag, link) in [
            (b'1', "top/other"),
            (b'2', "../../etc/passwd"),
            (b'3', ""),
            (b'4', ""),
            (b'6', ""),
            (b'7', ""),
            (b'S', ""),
            (b'V', ""),
            (b'K', "x"),
        ] {
            let tar = tar_bytes(
                &[TarItem::Other(
                    "top/thing".to_owned(),
                    typeflag,
                    link.to_owned(),
                )],
                true,
            );
            let error = entries(&tar).expect_err(&format!("type {}", typeflag as char));
            assert!(matches!(error, UpdateError::Archive(_)), "{error:?}");
        }
    }

    #[test]
    fn damaged_archives_are_refused() {
        let good = tar_bytes(
            &[TarItem::File("top/a".to_owned(), b"hello".to_vec(), 0o644)],
            true,
        );
        entries(&good).expect("the undamaged archive reads");
        // A changed header byte: the checksum no longer matches.
        let mut bad = good.clone();
        bad[5] ^= 0x01;
        assert!(entries(&bad).is_err(), "checksum");
        // Not a tar header at all.
        let mut bad = good.clone();
        bad[257..265].copy_from_slice(b"xxxxxxxx");
        let bad = {
            let mut header: [u8; BLOCK] = bad[..BLOCK].try_into().unwrap();
            header = crate::tests::with_checksum(header);
            let mut bytes = header.to_vec();
            bytes.extend_from_slice(&bad[BLOCK..]);
            bytes
        };
        assert!(entries(&bad).is_err(), "magic");
        // Cut inside the data, inside the end marker, and with no end marker.
        for cut in [BLOCK + 3, BLOCK * 2 + 100, BLOCK * 2] {
            assert!(entries(&good[..cut]).is_err(), "cut at {cut}");
        }
        // Something after the end.
        let mut bad = good.clone();
        bad.extend_from_slice(b"garbage");
        assert!(entries(&bad).is_err(), "trailing data");
        // A lone zero block followed by more entries.
        let mut bad = vec![0_u8; BLOCK];
        bad.extend_from_slice(&good);
        assert!(entries(&bad).is_err(), "lone zero block");
        // A long name with no entry after it.
        let bad = tar_bytes(&[TarItem::LongName("top/x".to_owned())], true);
        assert!(entries(&bad).is_err(), "dangling long name");
        // A folder with data, a file named like a folder.
        let bad = tar_bytes(
            &[TarItem::Other("top/d/".to_owned(), b'5', String::new())],
            true,
        );
        entries(&bad).expect("an empty folder");
        let mut header = tar_header("top/d/", 10, 0o755, b'5', "", true);
        header = crate::tests::with_checksum(header);
        let mut bad = header.to_vec();
        bad.extend_from_slice(&[0; BLOCK * 3]);
        assert!(entries(&bad).is_err(), "a folder with data");
        let bad = tar_bytes(
            &[TarItem::File("top/f/".to_owned(), b"x".to_vec(), 0o644)],
            true,
        );
        assert!(entries(&bad).is_err(), "a file named like a folder");
    }

    #[test]
    fn numeric_fields_and_pax_records_are_parsed_strictly() {
        assert_eq!(octal(b"0000644\0", "mode").unwrap(), 0o644);
        assert_eq!(octal(b"   755 \0", "mode").unwrap(), 0o755);
        assert_eq!(octal(b"00000000012\0", "size").unwrap(), 10);
        for bad in [
            b"\0\0\0\0\0\0\0\0".as_slice(),
            b"0000648\0",
            b"12 34\0\0\0",
            b"\x80\0\0\0\0\0\0\x01",
            b"-0000001",
        ] {
            assert!(octal(bad, "field").is_err(), "{bad:?}");
        }
        let record = |key: &str, value: &str| crate::tests::pax_record(key, value);
        let data = format!("{}{}", record("path", "top/a b"), record("size", "12"));
        assert_eq!(
            pax_records(data.as_bytes()).unwrap(),
            (Some("top/a b".to_owned()), Some(12))
        );
        // The length counts its own digits: 9 bytes here, 19 with ten x's.
        assert_eq!(record("path", "x"), "9 path=x\n");
        assert_eq!(
            record("path", &"x".repeat(10)),
            format!("19 path={}\n", "x".repeat(10))
        );
        for bad in [
            "5 a=b\n".to_owned(),
            "100 path=x\n".to_owned(),
            "8 pathx\n".to_owned(),
            "x path=y\n".to_owned(),
            record("size", "1a"),
            record("size", ""),
            "12 path=abc".to_owned(),
        ] {
            assert!(pax_records(bad.as_bytes()).is_err(), "{bad:?}");
        }
    }

    /// Seeded random damage to a good archive, with the checksums of whatever still looks like
    /// a header put right again (so the damage reaches the sizes, names, types and framing): every
    /// read ends in entries or an error, never a panic, and the work stays bounded.
    #[test]
    fn damaged_archives_never_panic() {
        let seed = tar_bytes(
            &[
                TarItem::Dir("top/".to_owned()),
                TarItem::File("top/a".to_owned(), vec![b'a'; 700], 0o755),
                TarItem::LongName(format!("top/{}", "n".repeat(130))),
                TarItem::File("x".to_owned(), b"long".to_vec(), 0o644),
                TarItem::Pax(vec![("path".to_owned(), "top/pax".to_owned())]),
                TarItem::File("y".to_owned(), b"pax".to_vec(), 0o644),
                TarItem::Global(vec![("comment".to_owned(), "c".to_owned())]),
                TarItem::File("top/b".to_owned(), Vec::new(), 0o644),
            ],
            true,
        );
        let mut state = 0x5eed_u64;
        let mut next = move || {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        let started = std::time::Instant::now();
        for _ in 0..3000 {
            let mut bytes = seed.clone();
            for _ in 0..=next() % 6 {
                if bytes.is_empty() {
                    break;
                }
                let at = (next() % bytes.len() as u64) as usize;
                match next() % 5 {
                    0 => bytes[at] = next() as u8,
                    1 => bytes[at] ^= 1 << (next() % 8),
                    2 => bytes[at] = b'0' + (next() % 8) as u8,
                    3 => bytes[at] = 0,
                    _ => bytes.truncate(at),
                }
            }
            for block in bytes.chunks_exact_mut(BLOCK) {
                if &block[257..262] == b"ustar" {
                    let header: [u8; BLOCK] = (&*block).try_into().unwrap();
                    block.copy_from_slice(&crate::tests::with_checksum(header));
                }
            }
            let mut reader = TarReader::new(bytes.as_slice());
            let mut entries = 0;
            while let Ok(Some(_)) = reader.next_entry(50) {
                let _ = io::copy(&mut reader.data(), &mut io::sink());
                entries += 1;
                assert!(entries <= 50, "the header limit holds");
            }
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }

    #[test]
    fn the_header_limit_counts_every_header() {
        let items: Vec<TarItem> = (0..5)
            .map(|index| TarItem::File(format!("top/{index}"), Vec::new(), 0o644))
            .collect();
        let tar = tar_bytes(&items, true);
        let mut reader = TarReader::new(tar.as_slice());
        for _ in 0..3 {
            reader.next_entry(3).unwrap().unwrap();
        }
        assert!(
            reader.next_entry(3).is_err(),
            "a fourth header over the limit of 3"
        );
    }
}
