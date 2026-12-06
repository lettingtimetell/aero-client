//! Linux: replay exports through an `ffmpeg` found on PATH, a separate program (nothing is
//! linked), which the writer feeds our frames and sound through a pipe. See `writer.rs`.

pub(crate) mod command;
pub(crate) mod mkv;
#[cfg(target_os = "linux")]
pub mod probe;
#[cfg(target_os = "linux")]
mod process;
#[cfg(target_os = "linux")]
pub(crate) mod writer;
