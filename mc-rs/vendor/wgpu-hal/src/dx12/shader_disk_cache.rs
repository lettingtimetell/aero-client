//! Aero Client patch (shader cache on disk; see AERO-PATCH.md beside Cargo.toml). This file is
//! new.
//!
//! The device's `ShaderCache` lives as long as the device, so every start compiled every shader
//! again: FXC takes from a few to a few hundred milliseconds for each one. This keeps what the
//! compiler returned in a folder ([`set_dir`]), one file per shader, named by a hash of all the
//! compiler is given: the compiler and its flags, the target (stage and shader model), the entry
//! point, the source name and the HLSL source, and of this crate's version (another version may
//! give the compiler other arguments). A later start loads the file instead of compiling.
//!
//! A file holds a header and then the bytecode exactly as the compiler returned it. The header has
//! a format version, a second hash of the key and the key's length, and the bytecode's length and
//! checksum. A file that is missing, unreadable or short, of another format version, written for
//! another key, or whose bytecode fails its checksum is compiled again and replaced. A file is
//! written whole under a temporary name and then renamed, so a start that stops halfway leaves no
//! partial entry. The folder is kept under [`MAX_FILES`] files and [`MAX_BYTES`] bytes, the oldest
//! files going first.

use alloc::{string::String, vec::Vec};
use core::ffi::CStr;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant, SystemTime},
};

/// Where compiled shaders are kept; `None` (the default) keeps nothing.
static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The folder was pruned in this process (at its first new entry).
static PRUNED: AtomicBool = AtomicBool::new(false);

/// Numbers this process's temporary files.
static TEMPORARY: AtomicU32 = AtomicU32::new(0);

/// The start of every file.
const MAGIC: &[u8; 8] = b"AERODXSC";
/// The file format; a file of another version is compiled again.
const VERSION: u32 = 1;
/// Magic, version, key check, key length, bytecode length, bytecode checksum.
const HEADER: usize = 8 + 4 + 8 + 8 + 4 + 8;

/// The most files the folder keeps.
pub(super) const MAX_FILES: usize = 4096;
/// The most bytes the folder keeps.
pub(super) const MAX_BYTES: u64 = 64 << 20;
/// A temporary file this old was left by a start that stopped while writing it.
const STALE_TEMPORARY: Duration = Duration::from_secs(60 * 60);

/// Keep compiled shaders in `dir` (made when first needed), or none (`None`, the default), for
/// shaders compiled from now on.
pub fn set_dir(dir: Option<PathBuf>) {
    *DIR.lock().unwrap_or_else(PoisonError::into_inner) = dir;
}

fn dir() -> Option<PathBuf> {
    DIR.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The compiled shader for this compile: the one an earlier start kept, or `compile`'s, kept for
/// later starts. `compiler` names the compiler and its flags. Without a folder, `compile`'s.
pub(super) fn compile_or_load(
    compiler: impl FnOnce() -> String,
    target: &str,
    entry_point: &str,
    source_name: Option<&CStr>,
    source: &str,
    compile: impl FnOnce() -> Result<super::CompiledShader, crate::PipelineError>,
) -> Result<super::CompiledShader, crate::PipelineError> {
    let started = Instant::now();
    let Some(dir) = dir() else {
        let shader = compile();
        log::debug!(
            "{entry_point} ({target}): compiled in {:?}",
            started.elapsed()
        );
        return shader;
    };
    let compiler = compiler();
    let key = Key::new(&compiler, target, entry_point, source_name, source);
    let path = dir.join(key.file_name());
    if let Some(bytecode) = fs::read(&path).ok().and_then(|file| decode(&key, file)) {
        log::debug!(
            "{entry_point} ({target}): loaded in {:?} from {}",
            started.elapsed(),
            path.display()
        );
        return Ok(super::CompiledShader::Precompiled(bytecode));
    }
    let shader = compile()?;
    let compiled = started.elapsed();
    match store(&dir, &path, &key, shader.bytecode()) {
        Ok(()) => log::debug!(
            "{entry_point} ({target}): compiled in {compiled:?}, kept in {}",
            path.display()
        ),
        Err(error) => log::debug!(
            "{entry_point} ({target}): compiled in {compiled:?}, not kept in {}: {error}",
            path.display()
        ),
    }
    Ok(shader)
}

impl super::CompiledShader {
    /// The bytecode, as D3D12 takes it.
    fn bytecode(&self) -> &[u8] {
        let native = self.create_native_shader();
        // SAFETY: the blob or vector `native` points into is `self`'s, which outlives the slice.
        unsafe { core::slice::from_raw_parts(native.pShaderBytecode.cast(), native.BytecodeLength) }
    }
}

/// All a compiled shader depends on.
struct Key<'a> {
    parts: [&'a [u8]; 6],
}

const FNV64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV64_PRIME: u64 = 0x0000_0100_0000_01b3;
const FNV128_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

/// FNV-1a, 64 bits, continued from `hash`.
fn fnv64(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(FNV64_PRIME)
    })
}

/// FNV-1a, 128 bits, continued from `hash`.
fn fnv128(hash: u128, bytes: &[u8]) -> u128 {
    bytes.iter().fold(hash, |hash, &byte| {
        (hash ^ u128::from(byte)).wrapping_mul(FNV128_PRIME)
    })
}

impl<'a> Key<'a> {
    fn new(
        compiler: &'a str,
        target: &'a str,
        entry_point: &'a str,
        source_name: Option<&'a CStr>,
        source: &'a str,
    ) -> Self {
        Self {
            parts: [
                env!("CARGO_PKG_VERSION").as_bytes(),
                compiler.as_bytes(),
                target.as_bytes(),
                entry_point.as_bytes(),
                source_name.map_or(&[][..], CStr::to_bytes),
                source.as_bytes(),
            ],
        }
    }

    /// The file's name: a 128-bit hash of the format version and of every part, each after its
    /// length, so that no two keys run together.
    fn file_name(&self) -> String {
        let hash = self.parts.iter().fold(
            fnv128(FNV128_OFFSET, &VERSION.to_le_bytes()),
            |hash, part| fnv128(fnv128(hash, &(part.len() as u64).to_le_bytes()), part),
        );
        format!("{hash:032x}.bin")
    }

    /// A second hash, kept in the file: a 64-bit one of the parts, last first.
    fn check(&self) -> u64 {
        self.parts.iter().rev().fold(FNV64_OFFSET, |hash, part| {
            fnv64(fnv64(hash, &(part.len() as u64).to_le_bytes()), part)
        })
    }

    fn len(&self) -> u64 {
        self.parts.iter().map(|part| part.len() as u64).sum()
    }
}

/// The file for `bytecode` compiled for `key`; `None` past 4 GiB.
fn encode(key: &Key<'_>, bytecode: &[u8]) -> Option<Vec<u8>> {
    let len = u32::try_from(bytecode.len()).ok()?;
    let mut file = Vec::with_capacity(HEADER + bytecode.len());
    file.extend_from_slice(MAGIC);
    file.extend_from_slice(&VERSION.to_le_bytes());
    file.extend_from_slice(&key.check().to_le_bytes());
    file.extend_from_slice(&key.len().to_le_bytes());
    file.extend_from_slice(&len.to_le_bytes());
    file.extend_from_slice(&fnv64(FNV64_OFFSET, bytecode).to_le_bytes());
    file.extend_from_slice(bytecode);
    Some(file)
}

/// The bytecode in `file`, if it is a whole file of this format, written for `key`.
fn decode(key: &Key<'_>, mut file: Vec<u8>) -> Option<Vec<u8>> {
    let header = file.get(..HEADER)?;
    let u32_at = |at: usize| {
        u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
    };
    let u64_at = |at: usize| (u64::from(u32_at(at + 4)) << 32) | u64::from(u32_at(at));
    let bytecode = &file[HEADER..];
    let whole = header[..8] == MAGIC[..]
        && u32_at(8) == VERSION
        && u64_at(12) == key.check()
        && u64_at(20) == key.len()
        && usize::try_from(u32_at(28)).ok() == Some(bytecode.len())
        && u64_at(32) == fnv64(FNV64_OFFSET, bytecode)
        // A DXBC container, as FXC and DXC both write.
        && bytecode.starts_with(b"DXBC");
    if !whole {
        return None;
    }
    file.drain(..HEADER);
    Some(file)
}

/// Keep `bytecode` compiled for `key` at `path`, in `dir`.
fn store(dir: &Path, path: &Path, key: &Key<'_>, bytecode: &[u8]) -> io::Result<()> {
    let file = encode(key, bytecode).ok_or_else(|| io::Error::other("over 4 GiB"))?;
    fs::create_dir_all(dir)?;
    if !PRUNED.swap(true, Ordering::Relaxed) {
        prune(dir);
    }
    let temporary = path.with_extension(format!(
        "{}-{}.tmp",
        std::process::id(),
        TEMPORARY.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&temporary, &file)?;
    fs::rename(&temporary, path).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

/// Keep the folder under [`MAX_FILES`] files and [`MAX_BYTES`] bytes: past either, the oldest
/// files go until a quarter of each is free. A start that stopped while writing left a temporary
/// file: one older than [`STALE_TEMPORARY`] goes too.
fn prune(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified = meta.modified().ok();
        let path = entry.path();
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("bin") => files.push((modified, meta.len(), path)),
            Some("tmp")
                if modified
                    .and_then(|modified| now.duration_since(modified).ok())
                    .is_some_and(|age| age > STALE_TEMPORARY) =>
            {
                let _ = fs::remove_file(&path);
            }
            _ => {}
        }
    }
    let mut count = files.len();
    let mut bytes: u64 = files.iter().map(|(_, len, _)| len).sum();
    if count <= MAX_FILES && bytes <= MAX_BYTES {
        return;
    }
    files.sort_by_key(|(modified, _, _)| *modified);
    for (_, len, path) in files {
        if count <= MAX_FILES / 4 * 3 && bytes <= MAX_BYTES / 4 * 3 {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            count -= 1;
            bytes -= len;
        }
    }
    log::debug!(
        "shader cache {}: pruned to {count} files, {bytes} bytes",
        dir.display()
    );
}
