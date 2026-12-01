//! This crate's tests run the flate2 backend the client links.
//!
//! The client gets flate2's zlib-rs backend through the `zip` crate's `deflate` feature, and this
//! crate's `Cargo.toml` turns the same feature on for its tests. Built on its own, the crate would
//! get flate2's default miniz_oxide backend, and its compression tests would run other deflate and
//! inflate code than the client does.

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

/// `Compress::new_with_window_bits` exists only with a zlib-family backend, so this test does not
/// compile on miniz_oxide (and no C zlib is enabled for flate2 in this workspace: it is zlib-rs).
/// The round trip is the check that the backend works with the window vanilla uses.
#[test]
fn the_tests_run_flate2_on_the_clients_zlib_backend() {
    let payload: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
    let mut deflate = Compress::new_with_window_bits(Compression::default(), true, 15);
    let mut compressed = Vec::with_capacity(payload.len() + 64);
    let status = deflate
        .compress_vec(&payload, &mut compressed, FlushCompress::Finish)
        .expect("deflate");
    assert_eq!(status, Status::StreamEnd);

    let mut inflate = Decompress::new_with_window_bits(true, 15);
    let mut inflated = Vec::with_capacity(payload.len() + 16);
    let status = inflate
        .decompress_vec(&compressed, &mut inflated, FlushDecompress::Finish)
        .expect("inflate");
    assert_eq!(status, Status::StreamEnd);
    assert_eq!(inflated, payload);
}
