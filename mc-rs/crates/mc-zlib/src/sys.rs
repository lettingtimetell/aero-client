//! zlib's C API: every `unsafe` call of the crate (the crate root denies `unsafe_code` elsewhere).
#![allow(unsafe_code)]

use std::ffi::{c_int, c_uint, c_ulong, c_void, CStr};
use std::ptr;

use libz_sys as z;

extern "C" {
    // The C runtime's allocator, which zlib itself uses when a stream names none (`zcalloc` and
    // `zcfree` in zutil.c). libz-sys's `z_stream` cannot say "none": its allocator fields are
    // non-nullable function pointers, so the stream names these two shims instead.
    fn malloc(size: usize) -> *mut c_void;
    fn free(ptr: *mut c_void);
}

/// zlib's `alloc_func`: `items * size` bytes from `malloc`, or null when that overflows.
unsafe extern "C" fn zalloc(_opaque: z::voidpf, items: z::uInt, size: z::uInt) -> z::voidpf {
    match (items as usize).checked_mul(size as usize) {
        // SAFETY: `malloc` takes any size and returns null on failure, which zlib checks.
        Some(bytes) => unsafe { malloc(bytes) },
        None => ptr::null_mut(),
    }
}

/// zlib's `free_func`.
unsafe extern "C" fn zfree(_opaque: z::voidpf, address: z::voidpf) {
    // SAFETY: zlib frees only pointers `zalloc` returned, each once.
    unsafe { free(address) }
}

/// The version of the zlib linked into the program (`zlibVersion`).
pub(crate) fn version() -> &'static str {
    // SAFETY: `zlibVersion` returns a pointer to a static, NUL-terminated ASCII string.
    let version = unsafe { CStr::from_ptr(z::zlibVersion()) };
    version.to_str().unwrap_or("unknown")
}

/// One zlib deflate stream, initialised and owned.
///
/// The `z_stream` is boxed because zlib's state points back at it (`deflateStateCheck` compares
/// `s->strm` with the stream it is given), so it must not move once initialised.
pub(crate) struct DeflateStream {
    strm: Box<z::z_stream>,
}

// SAFETY: the `z_stream` and the zlib state behind it belong to this value alone: nothing else
// points into them, and between calls `next_in`/`next_out` are null, so no pointer into a
// caller's buffer survives a call. zlib keeps no global or thread-local state for a stream, so a
// stream may move to another thread. Every method takes `&mut self`, so a shared reference
// gives no access to the stream at all.
unsafe impl Send for DeflateStream {}
// SAFETY: as above.
unsafe impl Sync for DeflateStream {}

impl DeflateStream {
    /// `deflateInit2(strm, level, Z_DEFLATED, window_bits, mem_level, strategy)`.
    ///
    /// On failure, zlib's return code (zlib frees whatever it allocated before failing).
    pub(crate) fn new(
        level: c_int,
        window_bits: c_int,
        mem_level: c_int,
        strategy: c_int,
    ) -> Result<DeflateStream, c_int> {
        let mut strm = Box::new(z::z_stream {
            next_in: ptr::null_mut(),
            avail_in: 0,
            total_in: 0,
            next_out: ptr::null_mut(),
            avail_out: 0,
            total_out: 0,
            msg: ptr::null_mut(),
            state: ptr::null_mut(),
            zalloc,
            zfree,
            opaque: ptr::null_mut(),
            data_type: 0,
            adler: 0,
            reserved: 0,
        });
        // SAFETY: `strm` is a fully initialised `z_stream` at a stable address with allocator
        // functions set; the version string is the linked library's own and the size is this
        // binding's `z_stream`, both of which zlib checks before touching anything.
        let code = unsafe {
            z::deflateInit2_(
                &mut *strm,
                level,
                z::Z_DEFLATED,
                window_bits,
                mem_level,
                strategy,
                z::zlibVersion(),
                std::mem::size_of::<z::z_stream>() as c_int,
            )
        };
        if code == z::Z_OK {
            Ok(DeflateStream { strm })
        } else {
            Err(code)
        }
    }

    /// `deflateBound(strm, len)`: the most bytes one stream of `len` input bytes takes.
    pub(crate) fn bound(&mut self, len: c_ulong) -> c_ulong {
        // SAFETY: an initialised stream; `deflateBound` only reads its settings.
        unsafe { z::deflateBound(&mut *self.strm, len) }
    }

    /// One `deflate(strm, Z_FINISH)` over all of `input` into `output`, then `deflateReset`.
    ///
    /// Returns `deflate`'s code (`Z_STREAM_END` when the whole stream fitted, or the reset's code
    /// if that failed after it) and the bytes written to `output`. `input` must be at most
    /// `c_uint::MAX` bytes; `output` beyond that is not used.
    pub(crate) fn finish(&mut self, input: &[u8], output: &mut [u8]) -> (c_int, usize) {
        let avail_out = c_uint::try_from(output.len()).unwrap_or(c_uint::MAX);
        // SAFETY: the slice is valid for writes of its length, which `avail_out` does not exceed.
        unsafe { self.run(input, output.as_mut_ptr(), avail_out) }
    }

    /// [`Self::finish`] into the spare capacity of `out`, which grows by the stream when all of it
    /// fitted (and is left as it was otherwise). Nothing is zero-filled first.
    pub(crate) fn finish_into(&mut self, input: &[u8], out: &mut Vec<u8>) -> c_int {
        let spare = out.spare_capacity_mut();
        let avail_out = c_uint::try_from(spare.len()).unwrap_or(c_uint::MAX);
        // SAFETY: the spare capacity is valid for writes of its length, which `avail_out` does not
        // exceed; zlib only ever writes through `next_out`, so it may be uninitialised.
        let (code, written) = unsafe { self.run(input, spare.as_mut_ptr().cast(), avail_out) };
        if code == z::Z_STREAM_END {
            // SAFETY: zlib initialised exactly `written` bytes at the start of the spare capacity,
            // and `written <= avail_out <= spare.len()`, so the new length is within capacity.
            unsafe { out.set_len(out.len() + written) };
        }
        code
    }

    /// The deflate call behind [`Self::finish`] and [`Self::finish_into`].
    ///
    /// # Safety
    ///
    /// `next_out` must be valid for writes of `avail_out` bytes for the duration of the call.
    unsafe fn run(&mut self, input: &[u8], next_out: *mut u8, avail_out: c_uint) -> (c_int, usize) {
        let avail_in = c_uint::try_from(input.len()).expect("input fits a zlib call");
        let strm = &mut *self.strm;
        // zlib only reads through `next_in` (it is `z_const` in zlib.h).
        strm.next_in = input.as_ptr().cast_mut();
        strm.avail_in = avail_in;
        strm.next_out = next_out;
        strm.avail_out = avail_out;
        // SAFETY: an initialised stream, used by one thread (`&mut self`); `next_in` points at a
        // live slice of `avail_in` bytes and `next_out` is valid for `avail_out` bytes (the
        // caller's contract) for the whole call.
        let code = unsafe { z::deflate(strm, z::Z_FINISH) };
        let written = (avail_out - strm.avail_out) as usize;
        strm.next_in = ptr::null_mut();
        strm.avail_in = 0;
        strm.next_out = ptr::null_mut();
        strm.avail_out = 0;
        // SAFETY: an initialised stream; the reset needs no buffers.
        let reset = unsafe { z::deflateReset(strm) };
        if code == z::Z_STREAM_END && reset != z::Z_OK {
            return (reset, written);
        }
        (code, written)
    }
}

impl Drop for DeflateStream {
    fn drop(&mut self) {
        // SAFETY: initialised by `deflateInit2_` (a failed one never builds a `DeflateStream`)
        // and ended once, here.
        unsafe { z::deflateEnd(&mut *self.strm) };
    }
}
