#![warn(missing_docs)]
// `deny`, not `forbid`: the one exception is zlib's C API (`sys.rs`), allowed on that module alone.
#![deny(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

//! Deflate that writes the bytes `java.util.zip.Deflater` writes.
//!
//! Vanilla compresses with the JDK's `Deflater`, which runs zlib, the reference C library, at the
//! default level (6) with a 32 KiB window, memory level 8 and the default strategy. With those
//! settings zlib writes the same bytes in every release checked (1.2.8, 1.2.11, 1.3.1, 1.3.2 and
//! 1.4) and every JDK checked (8 and 21). `flate2`'s Rust backends write valid streams that
//! inflate to the same data, but they are different bytes.
//!
//! Where the client must send exactly the bytes vanilla sends, it deflates here: this crate
//! compiles zlib from the source the `libz-sys` crate bundles and links it statically (`static`
//! keeps libz-sys from linking a system zlib; on Windows, where it would prefer a zlib vcpkg
//! finds, the workspace's `.cargo/config.toml` sets `VCPKGRS_NO_ZLIB`). Inflating, and deflate
//! everywhere else, stay on `flate2`, whose backend this crate does not change.
//!
//! `tests/java_deflater.rs` checks the output against what the JDK's own classes write, both
//! containers, for inputs from empty to past zlib's block and window limits
//! (`javaref/JavaDeflaterRef.java` writes the reference).

mod sys;

use std::fmt;

/// `Deflater.DEFAULT_COMPRESSION`, which zlib maps to level 6.
const DEFAULT_COMPRESSION: i32 = -1;
/// zlib's largest window, 2^15 bytes (`MAX_WBITS`). Negative selects raw deflate.
const WINDOW_BITS: i32 = 15;
/// The memory level the JDK passes to `deflateInit2` (`DEF_MEM_LEVEL` in `Deflater.c`).
const MEM_LEVEL: i32 = 8;
/// `Deflater.DEFAULT_STRATEGY` (`Z_DEFAULT_STRATEGY`).
const DEFAULT_STRATEGY: i32 = 0;

/// What wraps the deflate data, as `Deflater`'s `nowrap` flag chooses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Raw deflate data, no header or trailer: `new Deflater(level, true)`. `GZIPOutputStream`
    /// writes this inside a gzip member.
    Raw,
    /// The zlib container: a two-byte header, the deflate data and an Adler-32 trailer
    /// (`new Deflater()`).
    Zlib,
}

/// Why a stream could not be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeflateError {
    /// More input than one call takes ([`Deflater::MAX_INPUT`] bytes).
    InputTooLarge(usize),
    /// The output slice is shorter than the stream (see [`Deflater::max_compressed_len`]).
    OutputTooSmall,
    /// zlib could not allocate its state (`Z_MEM_ERROR`).
    OutOfMemory,
    /// Any other zlib return code. None is expected with these settings.
    Zlib(i32),
}

impl fmt::Display for DeflateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeflateError::InputTooLarge(len) => write!(
                f,
                "deflate input of {len} bytes is over {} bytes",
                Deflater::MAX_INPUT
            ),
            DeflateError::OutputTooSmall => f.write_str("deflate output buffer too small"),
            DeflateError::OutOfMemory => f.write_str("zlib could not allocate its state"),
            DeflateError::Zlib(code) => write!(f, "zlib returned {code}"),
        }
    }
}

impl std::error::Error for DeflateError {}

fn zlib_error(code: i32) -> DeflateError {
    if code == libz_sys::Z_MEM_ERROR {
        DeflateError::OutOfMemory
    } else {
        DeflateError::Zlib(code)
    }
}

/// A `java.util.zip.Deflater` at its default settings: level 6, a 32 KiB window, memory level 8,
/// the default strategy.
///
/// Each call writes one complete stream and leaves the deflater ready for the next, like the
/// JDK's `setInput`, `finish`, `deflate` until `finished`, then `reset`. Reusing one deflater for
/// many streams writes the same bytes as a new one for each.
pub struct Deflater {
    stream: sys::DeflateStream,
}

impl fmt::Debug for Deflater {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Deflater").finish_non_exhaustive()
    }
}

impl Deflater {
    /// The largest input one call takes: 1 GiB, far above any packet, and small enough that
    /// zlib's 32-bit lengths cannot overflow.
    pub const MAX_INPUT: usize = 1 << 30;

    /// `new Deflater(Deflater.DEFAULT_COMPRESSION, format == Format::Raw)`.
    ///
    /// java: `Deflater.<init>` -> `Deflater.c` `init`:
    /// `deflateInit2(strm, level, Z_DEFLATED, nowrap ? -MAX_WBITS : MAX_WBITS, DEF_MEM_LEVEL,
    /// strategy)`.
    ///
    /// # Errors
    ///
    /// [`DeflateError::OutOfMemory`] when zlib cannot allocate its state (about 256 KiB).
    pub fn new(format: Format) -> Result<Deflater, DeflateError> {
        let window_bits = match format {
            Format::Raw => -WINDOW_BITS,
            Format::Zlib => WINDOW_BITS,
        };
        let stream = sys::DeflateStream::new(
            DEFAULT_COMPRESSION,
            window_bits,
            MEM_LEVEL,
            DEFAULT_STRATEGY,
        )
        .map_err(zlib_error)?;
        Ok(Deflater { stream })
    }

    /// The most bytes [`Self::compress`] writes for `input_len` bytes (zlib's `deflateBound`).
    ///
    /// # Errors
    ///
    /// [`DeflateError::InputTooLarge`] over [`Self::MAX_INPUT`].
    pub fn max_compressed_len(&mut self, input_len: usize) -> Result<usize, DeflateError> {
        if input_len > Self::MAX_INPUT {
            return Err(DeflateError::InputTooLarge(input_len));
        }
        // Both conversions are lossless: MAX_INPUT and its bound are under 2^31.
        Ok(self.stream.bound(input_len as std::ffi::c_ulong) as usize)
    }

    /// Compress `input` as one complete stream into the start of `output` and return its length.
    ///
    /// An `output` of [`Self::max_compressed_len`] bytes always holds the stream.
    ///
    /// # Errors
    ///
    /// [`DeflateError::InputTooLarge`] over [`Self::MAX_INPUT`]; [`DeflateError::OutputTooSmall`]
    /// when the stream does not fit in `output` (what fitted is left there; the deflater is
    /// still ready for the next stream).
    pub fn compress(&mut self, input: &[u8], output: &mut [u8]) -> Result<usize, DeflateError> {
        if input.len() > Self::MAX_INPUT {
            return Err(DeflateError::InputTooLarge(input.len()));
        }
        match self.stream.finish(input, output) {
            (libz_sys::Z_STREAM_END, written) => Ok(written),
            // Output space ran out before the end of the stream (`Z_OK`), or there was none to
            // make progress with (`Z_BUF_ERROR`).
            (libz_sys::Z_OK | libz_sys::Z_BUF_ERROR, _) => Err(DeflateError::OutputTooSmall),
            (code, _) => Err(zlib_error(code)),
        }
    }

    /// [`Self::compress`], appending the stream to `out`: it reserves room for the whole stream
    /// and writes into it directly (no zero-fill), so a buffer reused across calls stops
    /// allocating once it is large enough.
    ///
    /// # Errors
    ///
    /// As [`Self::compress`]; `out` is then left as it was.
    pub fn compress_to_vec(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), DeflateError> {
        let bound = self.max_compressed_len(input.len())?;
        out.reserve(bound);
        match self.stream.finish_into(input, out) {
            libz_sys::Z_STREAM_END => Ok(()),
            libz_sys::Z_OK | libz_sys::Z_BUF_ERROR => Err(DeflateError::OutputTooSmall),
            code => Err(zlib_error(code)),
        }
    }
}

/// The version of the zlib in the program, e.g. `"1.4"`.
#[must_use]
pub fn zlib_version() -> &'static str {
    sys::version()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn deflate(format: Format, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        Deflater::new(format)
            .unwrap()
            .compress_to_vec(input, &mut out)
            .unwrap();
        out
    }

    fn inflate(format: Format, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        match format {
            Format::Raw => flate2::read::DeflateDecoder::new(data).read_to_end(&mut out),
            Format::Zlib => flate2::read::ZlibDecoder::new(data).read_to_end(&mut out),
        }
        .expect("a valid stream");
        out
    }

    /// Pseudo-random bytes, the same every run.
    fn noise(len: usize, mut seed: u64) -> Vec<u8> {
        (0..len)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect()
    }

    #[test]
    fn the_linked_library_is_zlib() {
        assert!(zlib_version().starts_with("1."), "{}", zlib_version());
    }

    #[test]
    fn an_empty_input_is_an_empty_final_block() {
        // One final fixed-Huffman block holding only the end-of-block code.
        assert_eq!(deflate(Format::Raw, b""), [0x03, 0x00]);
        // Header 78 9c (32 KiB window, default level), the same block, Adler-32 of nothing (1).
        assert_eq!(
            deflate(Format::Zlib, b""),
            [0x78, 0x9C, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]
        );
    }

    #[test]
    fn streams_inflate_back_for_every_size_and_shape() {
        let mut deflaters = [
            Deflater::new(Format::Raw).unwrap(),
            Deflater::new(Format::Zlib).unwrap(),
        ];
        for len in [
            0, 1, 2, 3, 257, 258, 259, 16_383, 16_384, 32_768, 32_769, 70_000,
        ] {
            for input in [
                vec![0u8; len],
                noise(len, len as u64 + 1),
                b"abc".repeat(len / 3),
            ] {
                for (deflater, format) in deflaters.iter_mut().zip([Format::Raw, Format::Zlib]) {
                    let mut out = Vec::new();
                    deflater.compress_to_vec(&input, &mut out).unwrap();
                    assert_eq!(inflate(format, &out), input, "{format:?}, {len} bytes");
                    // A reused deflater writes what a new one writes.
                    assert_eq!(out, deflate(format, &input), "{format:?}, {len} bytes");
                }
            }
        }
    }

    #[test]
    fn the_bound_always_holds_the_stream() {
        let mut deflater = Deflater::new(Format::Zlib).unwrap();
        for len in [0, 1, 100, 5000, 65_536] {
            // Random data does not compress: the stream is at its largest.
            let input = noise(len, 7);
            let bound = deflater.max_compressed_len(len).unwrap();
            let mut output = vec![0u8; bound];
            let written = deflater.compress(&input, &mut output).unwrap();
            assert!(written <= bound);
            assert_eq!(inflate(Format::Zlib, &output[..written]), input);
        }
    }

    #[test]
    fn a_short_output_is_an_error_and_the_deflater_recovers() {
        let mut deflater = Deflater::new(Format::Raw).unwrap();
        let input = noise(4096, 3);
        let mut small = [0u8; 100];
        assert_eq!(
            deflater.compress(&input, &mut small),
            Err(DeflateError::OutputTooSmall)
        );
        assert_eq!(
            deflater.compress(&input, &mut []),
            Err(DeflateError::OutputTooSmall)
        );
        let mut out = vec![1, 2, 3];
        deflater.compress_to_vec(&input, &mut out).unwrap();
        assert_eq!(&out[..3], &[1, 2, 3], "appended, not overwritten");
        assert_eq!(out[3..], deflate(Format::Raw, &input)[..]);
    }

    #[test]
    fn a_reused_vec_keeps_its_allocation() {
        let mut deflater = Deflater::new(Format::Zlib).unwrap();
        let input = noise(5000, 9);
        let mut out = Vec::new();
        deflater.compress_to_vec(&input, &mut out).unwrap();
        let first = out.clone();
        let (ptr, capacity) = (out.as_ptr(), out.capacity());
        out.clear();
        deflater.compress_to_vec(&input, &mut out).unwrap();
        assert_eq!(out, first);
        assert_eq!(
            (out.as_ptr(), out.capacity()),
            (ptr, capacity),
            "no reallocation"
        );
        assert_eq!(inflate(Format::Zlib, &out), input);
    }

    #[test]
    fn oversized_input_is_refused_before_zlib_sees_it() {
        let mut deflater = Deflater::new(Format::Zlib).unwrap();
        assert_eq!(
            deflater.max_compressed_len(Deflater::MAX_INPUT + 1),
            Err(DeflateError::InputTooLarge(Deflater::MAX_INPUT + 1))
        );
        assert!(deflater.max_compressed_len(Deflater::MAX_INPUT).is_ok());
    }

    #[test]
    fn a_deflater_can_move_to_another_thread() {
        let mut deflater = Deflater::new(Format::Zlib).unwrap();
        let first = {
            let mut out = Vec::new();
            deflater.compress_to_vec(b"hello hello", &mut out).unwrap();
            out
        };
        let second = std::thread::spawn(move || {
            let mut out = Vec::new();
            deflater.compress_to_vec(b"hello hello", &mut out).unwrap();
            out
        })
        .join()
        .unwrap();
        assert_eq!(first, second);
    }
}
