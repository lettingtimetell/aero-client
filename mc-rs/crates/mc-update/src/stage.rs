//! Extracting a verified release zip into its staging folder, safely.
//!
//! The zip's bytes are already verified (its SHA-256, and its signature when this build has a
//! key), so this is defence in depth against a bad package as much as against an attack: nothing
//! in the zip can land outside the staging folder, and nothing but plain files and folders is
//! created. zip 8.6's own `extract` helpers and its streaming reader are **not** used (they have
//! open advisories about link targets and names); entries are read one by one with
//! `ZipArchive::by_index`, in central-directory order, and each must pass all of these:
//!
//! - the crate's `enclosed_name()` must accept it, **and** this module's own check: printable
//!   ASCII only, `/` or `\` as separators, no leading separator, no `:` (drive letters, NTFS
//!   streams), no empty, `.` or `..` component, none ending in a dot or space, none of
//!   `< > " | ? *`, no Windows device name (`CON`, `NUL`, `COM1`...), bounded lengths;
//! - it must be under the top folder `Aero Client/`; only `app/...` and the [`ROOT_FILES`]
//!   (`Aero Client.exe`, `Play Aero Client.cmd`, `README.txt`) are extracted (anything else,
//!   `game/` included, is skipped and logged);
//! - no symbolic link and nothing but a plain file or folder (Unix mode bits checked too);
//! - no path twice (compared case-insensitively, as Windows does);
//! - at most [`Limits::max_entries`] entries; each file's bytes are **counted as read** against
//!   [`Limits::max_entry_bytes`] and the running total against [`Limits::max_total_bytes`] (the
//!   declared size is not trusted, and must match the count);
//! - files are created with `create_new` inside a staging folder this module creates empty.
//!
//! The result must contain `app/mc-client.exe` and `app/aero-install.json` naming this release's
//! version. The root files are optional: those a release has replace the
//! install's, the others stay as they are (the helper starts `app\mc-client.exe` after an update,
//! never a root file).
//!
//! # The Linux archive
//!
//! `Aero-Client-<version>-linux-x86_64.tar.gz` is read by [`crate::tarball`] (regular files and
//! folders only) with the same rules for names, duplicates, limits and new files. Its entries
//! share one top folder (the packaging script names it `Aero-Client-<version>-linux-x86_64`),
//! which is extracted as `Aero Client` like the zip's, so a staged release looks the same on
//! both platforms. Only `app/...` and the Linux root files ([`Platform::root_files`]) are
//! extracted. On Linux a file whose mode in the archive has an execute bit is created `0755`
//! (`app/mc-client`, the scripts), every other `0644` (both less the player's umask): the
//! permissions survive the update, and nothing setuid, group- or world-writable is ever made. The
//! result must contain `app/mc-client` and a marker naming this version and `linux-x86_64`.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};

use crate::error::UpdateError;
use crate::install::{InstallMarker, Platform, APP_DIR, MARKER_FILE};
use crate::tarball::{Kind, TarReader};

/// The release zip's top folder, and the extracted release's folder on every platform.
pub const TOP_DIR: &str = "Aero Client";

/// Files next to `app/` that an update replaces too (this build's platform's,
/// [`Platform::root_files`]): on Windows the starter, the older `.cmd`, the readme.
pub const ROOT_FILES: &[&str] = Platform::CURRENT.root_files();

/// The longest entry name accepted, in bytes.
const MAX_NAME_BYTES: usize = 240;
/// The longest path component accepted.
const MAX_COMPONENT_BYTES: usize = 120;

/// Caps on what one release may extract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Entries in the zip.
    pub max_entries: usize,
    /// Bytes of one file.
    pub max_entry_bytes: u64,
    /// Bytes of all files.
    pub max_total_bytes: u64,
}

impl Default for Limits {
    /// Far above today's package (about 15 files, 50 MB unpacked), far below harm.
    fn default() -> Limits {
        Limits {
            max_entries: 4096,
            max_entry_bytes: 512 * 1024 * 1024,
            max_total_bytes: 1024 * 1024 * 1024,
        }
    }
}

/// A release extracted into a staging folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staged {
    /// The extracted `Aero Client` folder.
    pub root: PathBuf,
    /// Files written.
    pub files: usize,
    /// Bytes written.
    pub bytes: u64,
    /// The SHA-256 of `app/mc-client.exe`.
    pub exe_sha256: String,
}

fn archive_error(message: impl Into<String>) -> UpdateError {
    UpdateError::Archive(message.into())
}

/// The checked components of an entry name (see the module docs), without a directory's
/// trailing separator.
pub fn checked_components(name: &str) -> Result<Vec<&str>, UpdateError> {
    let refuse = |why: &str| archive_error(format!("unsafe entry name ({why})"));
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return Err(refuse("length"));
    }
    if !name.bytes().all(|byte| (0x20..0x7f).contains(&byte)) {
        return Err(refuse("not printable ASCII"));
    }
    if name.starts_with(['/', '\\']) {
        return Err(refuse("absolute"));
    }
    if name.contains(':') {
        return Err(refuse("drive or stream"));
    }
    let trimmed = name
        .strip_suffix('/')
        .or_else(|| name.strip_suffix('\\'))
        .unwrap_or(name);
    let parts: Vec<&str> = trimmed.split(['/', '\\']).collect();
    for part in &parts {
        check_component(part).map_err(refuse)?;
    }
    Ok(parts)
}

fn check_component(part: &str) -> Result<(), &'static str> {
    if part.is_empty() || part == "." || part == ".." {
        return Err("empty, . or ..");
    }
    if part.len() > MAX_COMPONENT_BYTES {
        return Err("component length");
    }
    if part.ends_with(['.', ' ']) || part.starts_with(' ') {
        return Err("leading or trailing dot or space");
    }
    if part.contains(['<', '>', '"', '|', '?', '*']) {
        return Err("reserved character");
    }
    let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit());
    if device {
        return Err("device name");
    }
    Ok(())
}

/// Where an entry of the Windows zip goes: `None` to skip it, else its path below the staging
/// folder.
fn destination(parts: &[&str], is_dir: bool) -> Result<Option<PathBuf>, UpdateError> {
    if parts.first() != Some(&TOP_DIR) {
        return Err(archive_error(format!(
            "an entry outside the {TOP_DIR} folder"
        )));
    }
    Ok(kept(&parts[1..], is_dir, Platform::WindowsX64))
}

/// Where an entry goes, given its components below the archive's top folder (`rest`): `None` to
/// skip it, else its path below the staging folder (in [`TOP_DIR`]).
fn kept(rest: &[&str], is_dir: bool, platform: Platform) -> Option<PathBuf> {
    let keep = match rest {
        [] => is_dir,
        [app, ..] if *app == APP_DIR => true,
        [file] => !is_dir && platform.root_files().contains(file),
        _ => false,
    };
    keep.then(|| {
        std::iter::once(TOP_DIR)
            .chain(rest.iter().copied())
            .collect()
    })
}

/// Create a staged file that must not exist yet. On Unix, `executable` makes it `0755`, else
/// `0644` (less the umask, as for every new file).
fn create_staged_file(path: &Path, executable: bool) -> Result<File, UpdateError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(if executable { 0o755 } else { 0o644 });
    }
    #[cfg(not(unix))]
    let _ = executable;
    options
        .open(path)
        .map_err(|error| UpdateError::io("creating a staged file", error))
}

/// Copy `reader` into `out`, counting bytes as they are read; more than `budget` is an error.
fn copy_counted(
    reader: &mut impl Read,
    out: &mut impl Write,
    budget: u64,
    buffer: &mut [u8],
) -> Result<u64, UpdateError> {
    let mut copied = 0_u64;
    loop {
        let read = reader
            .read(buffer)
            .map_err(|error| archive_error(format!("reading an entry: {error}")))?;
        if read == 0 {
            return Ok(copied);
        }
        copied += read as u64;
        if copied > budget {
            return Err(UpdateError::Size(
                "an entry is larger than allowed".to_owned(),
            ));
        }
        out.write_all(&buffer[..read])
            .map_err(|error| UpdateError::io("writing a staged file", error))?;
    }
}

/// Extract the release archive of `platform`'s package at `archive` into `dest` (which must not
/// exist; it is created) and check the result is release `version`'s package for `platform`:
/// the Windows zip ([`stage_release`]) or the Linux `.tar.gz`. On any error the caller deletes
/// `dest`.
pub fn stage_release_for(
    archive: &Path,
    dest: &Path,
    version: &str,
    limits: &Limits,
    platform: Platform,
) -> Result<Staged, UpdateError> {
    match platform {
        Platform::WindowsX64 => stage_release(archive, dest, version, limits),
        Platform::LinuxX86_64 => stage_tar_gz(archive, dest, version, limits),
    }
}

/// Extract the Windows release zip at `zip_path` into `dest` (which must not exist; it is
/// created) and check the result is release `version`'s package. On any error the caller deletes
/// `dest`.
pub fn stage_release(
    zip_path: &Path,
    dest: &Path,
    version: &str,
    limits: &Limits,
) -> Result<Staged, UpdateError> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| UpdateError::io("creating the staging folder", error))?;
    }
    fs::create_dir(dest).map_err(|error| UpdateError::io("creating the staging folder", error))?;
    let file =
        File::open(zip_path).map_err(|error| UpdateError::io("opening the download", error))?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|error| archive_error(format!("not a zip: {error}")))?;
    if archive.len() > limits.max_entries {
        return Err(archive_error("too many entries"));
    }
    let mut seen = HashSet::new();
    let mut buffer = vec![0_u8; 1 << 16];
    let (mut files, mut total) = (0_usize, 0_u64);
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| archive_error(format!("entry {index}: {error}")))?;
        let name = entry.name().to_owned();
        if entry.enclosed_name().is_none() {
            return Err(archive_error("an entry escapes its folder"));
        }
        let parts = checked_components(&name)?;
        if entry.is_symlink() {
            return Err(archive_error("a link in the release"));
        }
        let is_dir = entry.is_dir();
        if !is_dir && !entry.is_file() {
            return Err(archive_error("an entry that is not a file or folder"));
        }
        if let Some(mode) = entry.unix_mode() {
            let kind = mode & 0o170_000;
            if kind != 0 && kind != 0o100_000 && kind != 0o040_000 {
                return Err(archive_error("an entry that is not a file or folder"));
            }
        }
        let Some(relative) = destination(&parts, is_dir)? else {
            tracing::info!(entry = %name, "release entry skipped (not part of the install)");
            continue;
        };
        if !seen.insert(parts.join("/").to_ascii_lowercase()) {
            return Err(archive_error("a path listed twice"));
        }
        let target = dest.join(&relative);
        if is_dir {
            fs::create_dir_all(&target)
                .map_err(|error| UpdateError::io("creating a staged folder", error))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| UpdateError::io("creating a staged folder", error))?;
        }
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|error| UpdateError::io("creating a staged file", error))?;
        let budget = limits
            .max_entry_bytes
            .min(limits.max_total_bytes.saturating_sub(total));
        let copied = copy_counted(&mut entry, &mut out, budget, &mut buffer)?;
        if copied != entry.size() {
            return Err(archive_error("an entry's size differs from its header"));
        }
        out.sync_all()
            .map_err(|error| UpdateError::io("writing a staged file", error))?;
        total += copied;
        files += 1;
    }
    finish_staging(dest, version, Platform::WindowsX64, files, total)
}

/// The staged release in `dest`, checked: `platform`'s package of `version`, and the hash of
/// its client.
fn finish_staging(
    dest: &Path,
    version: &str,
    platform: Platform,
    files: usize,
    bytes: u64,
) -> Result<Staged, UpdateError> {
    let root = dest.join(TOP_DIR);
    check_package_for(&root, version, platform)?;
    let exe_sha256 = crate::verify::sha256_file(&root.join(APP_DIR).join(platform.exe_name()))
        .map_err(|error| UpdateError::io("hashing the staged client", error))?;
    Ok(Staged {
        root,
        files,
        bytes,
        exe_sha256,
    })
}

/// Extract the Linux release archive (a `.tar.gz`) at `archive` into `dest` (see the module
/// docs). On any error the caller deletes `dest`.
fn stage_tar_gz(
    archive: &Path,
    dest: &Path,
    version: &str,
    limits: &Limits,
) -> Result<Staged, UpdateError> {
    let platform = Platform::LinuxX86_64;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| UpdateError::io("creating the staging folder", error))?;
    }
    fs::create_dir(dest).map_err(|error| UpdateError::io("creating the staging folder", error))?;
    let file =
        File::open(archive).map_err(|error| UpdateError::io("opening the download", error))?;
    // (The decoder buffers its input itself.)
    let mut tar = TarReader::new(flate2::read::GzDecoder::new(file));
    let mut top: Option<String> = None;
    let mut seen = HashSet::new();
    let mut buffer = vec![0_u8; 1 << 16];
    let (mut files, mut total) = (0_usize, 0_u64);
    while let Some(entry) = tar.next_entry(limits.max_entries)? {
        let parts = checked_components(&entry.name)?;
        // One top folder for every entry, whatever the packaging script named it.
        match &top {
            None => top = Some(parts[0].to_owned()),
            Some(name) if name == parts[0] => {}
            Some(_) => return Err(archive_error("entries outside the archive's one folder")),
        }
        let is_dir = entry.kind == Kind::Dir;
        // Every byte is decompressed, kept or not: skipped files count toward the total too.
        let budget = limits
            .max_entry_bytes
            .min(limits.max_total_bytes.saturating_sub(total));
        if entry.size > budget {
            return Err(UpdateError::Size(
                "an entry is larger than allowed".to_owned(),
            ));
        }
        let Some(relative) = kept(&parts[1..], is_dir, platform) else {
            if parts.len() > 1 {
                tracing::info!(entry = %entry.name, "release entry skipped (not part of the install)");
            } else {
                return Err(archive_error("a file outside the archive's folder"));
            }
            total += entry.size;
            continue;
        };
        if !seen.insert(parts[1..].join("/").to_ascii_lowercase()) {
            return Err(archive_error("a path listed twice"));
        }
        let target = dest.join(&relative);
        if is_dir {
            fs::create_dir_all(&target)
                .map_err(|error| UpdateError::io("creating a staged folder", error))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| UpdateError::io("creating a staged folder", error))?;
        }
        let mut out = create_staged_file(&target, entry.mode & 0o111 != 0)?;
        let copied = copy_counted(&mut tar.data(), &mut out, budget, &mut buffer)?;
        if copied != entry.size {
            return Err(archive_error("an entry's size differs from its header"));
        }
        out.sync_all()
            .map_err(|error| UpdateError::io("writing a staged file", error))?;
        total += copied;
        files += 1;
    }
    tar.finish()?;
    if top.is_none() {
        return Err(archive_error("an empty archive"));
    }
    finish_staging(dest, version, platform, files, total)
}

/// Whether the extracted `Aero Client` folder at `root` is release `version`'s package for this
/// build's platform.
pub fn check_package(root: &Path, version: &str) -> Result<(), UpdateError> {
    check_package_for(root, version, Platform::CURRENT)
}

/// Whether the extracted `Aero Client` folder at `root` is release `version`'s package for
/// `platform`: its client, and a marker naming `version` and `platform`.
pub fn check_package_for(
    root: &Path,
    version: &str,
    platform: Platform,
) -> Result<(), UpdateError> {
    let app = root.join(APP_DIR);
    for required in [app.join(platform.exe_name()), app.join(MARKER_FILE)] {
        if !required.is_file() {
            return Err(archive_error(format!(
                "the release has no {}",
                required.strip_prefix(root).unwrap_or(&required).display()
            )));
        }
    }
    let marker = InstallMarker::read_for(&app.join(MARKER_FILE), platform)
        .map_err(|_| archive_error("the release's install marker is unusable"))?;
    if marker.version != version {
        return Err(archive_error(format!(
            "the release's marker says {} for release {version}",
            marker.version
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{package_tar_gz, package_zip, write_tar_gz, write_zip, TarItem, ZipItem};

    /// The Windows package's marker for `version`.
    fn windows_marker(version: &str) -> String {
        InstallMarker::for_platform(version, Platform::WindowsX64).to_json()
    }

    fn stage(zip: &[u8], version: &str) -> (tempfile::TempDir, Result<Staged, UpdateError>) {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("release.zip");
        fs::write(&zip_path, zip).unwrap();
        let dest = dir.path().join("staging").join(version);
        let result = stage_release(&zip_path, &dest, version, &Limits::default());
        (dir, result)
    }

    /// Every file under `dir`, relative, with `/`.
    fn listing(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(next) = stack.pop() {
            for entry in fs::read_dir(&next).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let relative = path.strip_prefix(dir).unwrap();
                    out.push(relative.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn a_good_package_is_staged_with_only_the_install_files() {
        let zip = package_zip(
            "0.2.0",
            &[ZipItem::file("Aero Client/game/options.txt", b"x")],
        );
        let (dir, result) = stage(&zip, "0.2.0");
        let staged = result.expect("staged");
        assert_eq!(
            staged.root,
            dir.path().join("staging").join("0.2.0").join(TOP_DIR)
        );
        assert_eq!(
            listing(&dir.path().join("staging")),
            [
                "0.2.0/Aero Client/Aero Client.exe",
                "0.2.0/Aero Client/Play Aero Client.cmd",
                "0.2.0/Aero Client/README.txt",
                "0.2.0/Aero Client/app/aero-install.json",
                "0.2.0/Aero Client/app/licenses/NOTICE.txt",
                "0.2.0/Aero Client/app/mc-client.exe",
            ],
            "game/ is never extracted"
        );
        assert_eq!(
            staged.exe_sha256,
            crate::verify::sha256_file(&staged.root.join("app").join("mc-client.exe")).unwrap()
        );
        assert_eq!(staged.files, 6);
    }

    #[test]
    fn backslash_separators_from_windows_zips_work() {
        let items = [
            ZipItem::file("Aero Client\\app\\mc-client.exe", b"exe"),
            ZipItem::file(
                "Aero Client\\app\\aero-install.json",
                windows_marker("0.2.0").as_bytes(),
            ),
            ZipItem::file("Aero Client\\Aero Client.exe", b"starter"),
            ZipItem::file("Aero Client\\Play Aero Client.cmd", b"cmd"),
        ];
        let (dir, result) = stage(&write_zip(&items), "0.2.0");
        let staged = result.expect("staged");
        assert_eq!(
            fs::read(staged.root.join("Aero Client.exe")).unwrap(),
            b"starter"
        );
        drop(dir);
    }

    /// A release needs its client and its marker; the root files are optional
    /// (an install keeps the ones a release doesn't bring), and an older release's
    /// `app\launcher.ps1` is just another file of `app\`.
    #[test]
    fn the_root_files_are_optional_and_no_launcher_script_is_needed() {
        let marker = windows_marker("0.2.0");
        let app_only = [
            ZipItem::file("Aero Client/app/mc-client.exe", b"exe"),
            ZipItem::file("Aero Client/app/aero-install.json", marker.as_bytes()),
        ];
        let (dir, result) = stage(&write_zip(&app_only), "0.2.0");
        result.expect("app\\ alone is a release");
        assert_eq!(
            listing(&dir.path().join("staging")),
            [
                "0.2.0/Aero Client/app/aero-install.json",
                "0.2.0/Aero Client/app/mc-client.exe",
            ]
        );

        let with_script = package_zip(
            "0.2.0",
            &[ZipItem::file("Aero Client/app/launcher.ps1", b"# launcher")],
        );
        let (dir, result) = stage(&with_script, "0.2.0");
        let staged = result.expect("an older layout still stages");
        assert!(staged.root.join("app").join("launcher.ps1").is_file());
        assert!(staged.root.join("Aero Client.exe").is_file());
        drop(dir);

        // A starter anywhere but next to app\ is not one of the root files.
        let (dir, result) = stage(
            &package_zip(
                "0.2.0",
                &[ZipItem::file("Aero Client/extra/Aero Client.exe", b"x")],
            ),
            "0.2.0",
        );
        result.expect("staged");
        assert!(!dir.path().join("staging/0.2.0/Aero Client/extra").exists());
    }

    #[test]
    fn hostile_names_are_refused() {
        for name in [
            "../evil.txt",
            "Aero Client/../../evil.txt",
            "Aero Client/app/../../evil.txt",
            "Aero Client\\app\\..\\..\\evil.txt",
            "/Aero Client/app/x",
            "\\Aero Client\\app\\x",
            "C:/Windows/evil.dll",
            "C:evil.txt",
            "Aero Client/app/x.exe:stream",
            "Aero Client/app//x",
            "Aero Client/./app/x",
            "Aero Client/app/x.",
            "Aero Client/app/x ",
            "Aero Client/app/ x",
            "Aero Client/app/CON",
            "Aero Client/app/nul.txt",
            "Aero Client/app/com1.dll",
            "Aero Client/app/LPT9",
            "Aero Client/app/a<b",
            "Aero Client/app/a|b",
            "Aero Client/app/a?b",
            "Aero Client/app/caf\u{e9}.txt",
            "Aero Client/app/tab\there",
            "Other/app/mc-client.exe",
            "app/mc-client.exe",
        ] {
            let zip = package_zip("0.2.0", &[ZipItem::file(name, b"evil")]);
            let (dir, result) = stage(&zip, "0.2.0");
            assert!(result.is_err(), "{name:?} was accepted");
            assert!(!dir.path().join("evil.txt").exists());
            assert!(!dir.path().parent().unwrap().join("evil.txt").exists());
        }
    }

    #[test]
    fn links_and_duplicates_are_refused() {
        let zip = package_zip(
            "0.2.0",
            &[ZipItem::symlink("Aero Client/app/link", "../../x")],
        );
        let (_dir, result) = stage(&zip, "0.2.0");
        assert!(matches!(result, Err(UpdateError::Archive(_))), "{result:?}");

        let zip = package_zip(
            "0.2.0",
            &[ZipItem::file("Aero Client/app/MC-CLIENT.EXE", b"second")],
        );
        let (_dir, result) = stage(&zip, "0.2.0");
        assert!(result.is_err(), "the same file twice (case-insensitively)");
    }

    #[test]
    fn size_caps_count_the_bytes_actually_read() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("big.zip");
        let big = vec![0_u8; 300_000];
        fs::write(
            &zip_path,
            package_zip("0.2.0", &[ZipItem::file("Aero Client/app/big.bin", &big)]),
        )
        .unwrap();
        let small = Limits {
            max_entries: 100,
            max_entry_bytes: 100_000,
            max_total_bytes: 10_000_000,
        };
        let result = stage_release(&zip_path, &dir.path().join("a"), "0.2.0", &small);
        assert!(matches!(result, Err(UpdateError::Size(_))), "{result:?}");
        let total = Limits {
            max_entries: 100,
            max_entry_bytes: 10_000_000,
            max_total_bytes: 200_000,
        };
        let result = stage_release(&zip_path, &dir.path().join("b"), "0.2.0", &total);
        assert!(matches!(result, Err(UpdateError::Size(_))), "{result:?}");
        let few = Limits {
            max_entries: 3,
            ..Limits::default()
        };
        let result = stage_release(&zip_path, &dir.path().join("c"), "0.2.0", &few);
        assert!(matches!(result, Err(UpdateError::Archive(_))), "{result:?}");
        // The default limits take it.
        stage_release(
            &zip_path,
            &dir.path().join("d"),
            "0.2.0",
            &Limits::default(),
        )
        .expect("staged");
    }

    #[test]
    fn the_package_must_be_complete_and_for_this_version() {
        // The marker names another version.
        let zip = package_zip("0.2.0", &[]);
        let (_dir, result) = stage(&zip, "0.3.0");
        assert!(matches!(result, Err(UpdateError::Archive(_))), "{result:?}");
        // No client.
        let items = [
            ZipItem::file(
                "Aero Client/app/aero-install.json",
                windows_marker("0.2.0").as_bytes(),
            ),
            ZipItem::file("Aero Client/Aero Client.exe", b"starter"),
            ZipItem::file("Aero Client/Play Aero Client.cmd", b"cmd"),
        ];
        let (_dir, result) = stage(&write_zip(&items), "0.2.0");
        assert!(matches!(result, Err(UpdateError::Archive(_))), "{result:?}");
        // No marker.
        let items = [
            ZipItem::file("Aero Client/app/mc-client.exe", b"exe"),
            ZipItem::file("Aero Client/Aero Client.exe", b"starter"),
        ];
        let (_dir, result) = stage(&write_zip(&items), "0.2.0");
        assert!(matches!(result, Err(UpdateError::Archive(_))), "{result:?}");
        // Not a zip at all.
        let (_dir, result) = stage(b"PK not really", "0.2.0");
        assert!(matches!(result, Err(UpdateError::Archive(_))), "{result:?}");
    }

    #[test]
    fn the_staging_folder_must_be_new() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("r.zip");
        fs::write(&zip_path, package_zip("0.2.0", &[])).unwrap();
        let dest = dir.path().join("dest");
        fs::create_dir(&dest).unwrap();
        assert!(stage_release(&zip_path, &dest, "0.2.0", &Limits::default()).is_err());
    }

    // ---- the Linux archive ------------------------------------------------------------------

    fn stage_linux(
        archive: &[u8],
        version: &str,
    ) -> (tempfile::TempDir, Result<Staged, UpdateError>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("release.tar.gz");
        fs::write(&path, archive).unwrap();
        let dest = dir.path().join("staging").join(version);
        let result = stage_release_for(
            &path,
            &dest,
            version,
            &Limits::default(),
            Platform::LinuxX86_64,
        );
        (dir, result)
    }

    /// The Linux archive's top folder for `version`, as the packaging script names it.
    fn top(version: &str) -> String {
        format!("Aero-Client-{version}-linux-x86_64")
    }

    #[test]
    fn a_linux_archive_is_staged_with_its_root_files_and_permissions() {
        let archive = package_tar_gz(
            "0.2.0",
            &[
                TarItem::Dir(format!("{}/game/", top("0.2.0"))),
                TarItem::File(
                    format!("{}/game/options.txt", top("0.2.0")),
                    b"x".to_vec(),
                    0o644,
                ),
                TarItem::File(format!("{}/extra.sh", top("0.2.0")), b"x".to_vec(), 0o755),
            ],
        );
        let (dir, result) = stage_linux(&archive, "0.2.0");
        let staged = result.expect("staged");
        assert_eq!(
            staged.root,
            dir.path().join("staging").join("0.2.0").join(TOP_DIR),
            "the archive's folder is staged as Aero Client, like the zip's"
        );
        assert_eq!(
            listing(&dir.path().join("staging")),
            [
                "0.2.0/Aero Client/README.txt",
                "0.2.0/Aero Client/aero-client",
                "0.2.0/Aero Client/aero-client.desktop",
                "0.2.0/Aero Client/app/aero-install.json",
                "0.2.0/Aero Client/app/licenses/NOTICE.txt",
                "0.2.0/Aero Client/app/mc-client",
                "0.2.0/Aero Client/install-desktop-entry.sh",
            ],
            "game/ and files that are not the install's are never extracted"
        );
        assert_eq!(staged.files, 7);
        assert_eq!(
            staged.exe_sha256,
            crate::verify::sha256_file(&staged.root.join("app").join("mc-client")).unwrap()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |name: &str| {
                fs::metadata(staged.root.join(name))
                    .unwrap()
                    .permissions()
                    .mode()
            };
            for executable in ["app/mc-client", "aero-client", "install-desktop-entry.sh"] {
                assert_ne!(mode(executable) & 0o100, 0, "{executable} keeps +x");
            }
            for plain in ["README.txt", "aero-client.desktop", "app/aero-install.json"] {
                assert_eq!(mode(plain) & 0o111, 0, "{plain} is not executable");
            }
            for name in ["app/mc-client", "aero-client", "README.txt"] {
                assert_eq!(
                    mode(name) & 0o7022,
                    0,
                    "{name}: no setuid, no group or world write"
                );
            }
        }
    }

    #[test]
    fn hostile_linux_archives_are_refused() {
        let t = top("0.2.0");
        let cases: Vec<(&str, Vec<TarItem>)> = vec![
            (
                "parent",
                vec![TarItem::File(
                    format!("{t}/../evil.txt"),
                    b"e".to_vec(),
                    0o644,
                )],
            ),
            (
                "deep parent",
                vec![TarItem::File(
                    format!("{t}/app/../../evil.txt"),
                    b"e".to_vec(),
                    0o644,
                )],
            ),
            (
                "absolute",
                vec![TarItem::File(
                    "/tmp/evil.txt".to_owned(),
                    b"e".to_vec(),
                    0o644,
                )],
            ),
            (
                "drive",
                vec![TarItem::File(
                    format!("{t}/app/C:evil"),
                    b"e".to_vec(),
                    0o644,
                )],
            ),
            (
                "device name",
                vec![TarItem::File(
                    format!("{t}/app/nul.txt"),
                    b"e".to_vec(),
                    0o644,
                )],
            ),
            (
                "not ASCII",
                vec![TarItem::File(
                    format!("{t}/app/caf\u{e9}"),
                    b"e".to_vec(),
                    0o644,
                )],
            ),
            (
                "symbolic link",
                vec![TarItem::Other(
                    format!("{t}/app/link"),
                    b'2',
                    "../../x".to_owned(),
                )],
            ),
            (
                "hard link",
                vec![TarItem::Other(
                    format!("{t}/app/hard"),
                    b'1',
                    format!("{t}/README.txt"),
                )],
            ),
            (
                "device",
                vec![TarItem::Other(format!("{t}/app/dev"), b'3', String::new())],
            ),
            (
                "fifo",
                vec![TarItem::Other(format!("{t}/app/fifo"), b'6', String::new())],
            ),
            (
                "second top folder",
                vec![TarItem::File(
                    "Other/app/x".to_owned(),
                    b"e".to_vec(),
                    0o644,
                )],
            ),
            (
                "a file at the top",
                vec![TarItem::File("evil.txt".to_owned(), b"e".to_vec(), 0o644)],
            ),
            (
                "twice",
                vec![TarItem::File(
                    format!("{t}/app/MC-CLIENT"),
                    b"second".to_vec(),
                    0o755,
                )],
            ),
            (
                "long name escaping",
                vec![
                    TarItem::LongName(format!("{t}/app/../../evil.txt")),
                    TarItem::File("harmless".to_owned(), b"e".to_vec(), 0o644),
                ],
            ),
            (
                "pax path escaping",
                vec![
                    TarItem::Pax(vec![("path".to_owned(), "../evil.txt".to_owned())]),
                    TarItem::File(format!("{t}/app/harmless"), b"e".to_vec(), 0o644),
                ],
            ),
        ];
        for (case, items) in cases {
            let archive = package_tar_gz("0.2.0", &items);
            let (dir, result) = stage_linux(&archive, "0.2.0");
            assert!(result.is_err(), "{case} was accepted");
            assert!(!dir.path().join("evil.txt").exists(), "{case}");
            assert!(
                !dir.path().join("staging").join("evil.txt").exists(),
                "{case}"
            );
        }
    }

    #[test]
    fn a_linux_archive_must_be_complete_for_this_version_and_platform() {
        let t = top("0.2.0");
        // The marker names another version.
        let (_dir, result) = stage_linux(&package_tar_gz("0.2.0", &[]), "0.3.0");
        assert!(matches!(result, Err(UpdateError::Archive(_))), "{result:?}");
        // The marker names Windows: a Windows package in a Linux archive.
        let windows = InstallMarker::for_platform("0.2.0", Platform::WindowsX64).to_json();
        let items = [
            TarItem::Dir(format!("{t}/")),
            TarItem::File(format!("{t}/app/mc-client"), b"exe".to_vec(), 0o755),
            TarItem::File(
                format!("{t}/app/aero-install.json"),
                windows.into_bytes(),
                0o644,
            ),
        ];
        let (_dir, result) = stage_linux(&write_tar_gz(&items, true), "0.2.0");
        assert!(matches!(result, Err(UpdateError::Archive(_))), "{result:?}");
        // No client (a Windows client's name doesn't count).
        let linux = InstallMarker::for_platform("0.2.0", Platform::LinuxX86_64).to_json();
        let items = [
            TarItem::File(format!("{t}/app/mc-client.exe"), b"exe".to_vec(), 0o755),
            TarItem::File(
                format!("{t}/app/aero-install.json"),
                linux.into_bytes(),
                0o644,
            ),
        ];
        let (_dir, result) = stage_linux(&write_tar_gz(&items, true), "0.2.0");
        assert!(matches!(result, Err(UpdateError::Archive(_))), "{result:?}");
        // Nothing at all, not gzip, gzip but not tar.
        let (_dir, result) = stage_linux(&write_tar_gz(&[], true), "0.2.0");
        assert!(result.is_err(), "empty");
        let (_dir, result) = stage_linux(b"\x1f\x8b not really", "0.2.0");
        assert!(matches!(result, Err(UpdateError::Archive(_))), "{result:?}");
        let mut not_tar = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        not_tar.write_all(&[b'x'; 2048]).unwrap();
        let (_dir, result) = stage_linux(&not_tar.finish().unwrap(), "0.2.0");
        assert!(matches!(result, Err(UpdateError::Archive(_))), "{result:?}");
    }

    /// The marker and the archive formats keep the two platforms apart at staging too: the
    /// Windows zip is never a Linux release, nor the Linux archive a Windows one.
    #[test]
    fn the_windows_zip_and_the_linux_archive_never_cross() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("a.zip");
        fs::write(&zip, package_zip("0.2.0", &[])).unwrap();
        let tar = dir.path().join("a.tar.gz");
        fs::write(&tar, package_tar_gz("0.2.0", &[])).unwrap();
        let limits = Limits::default();
        let stage_as = |archive: &Path, name: &str, platform| {
            stage_release_for(archive, &dir.path().join(name), "0.2.0", &limits, platform)
        };
        assert!(stage_as(&zip, "w", Platform::WindowsX64).is_ok());
        assert!(stage_as(&tar, "l", Platform::LinuxX86_64).is_ok());
        assert!(stage_as(&zip, "zl", Platform::LinuxX86_64).is_err());
        assert!(stage_as(&tar, "tw", Platform::WindowsX64).is_err());
    }

    #[test]
    fn linux_size_caps_count_skipped_files_too() {
        let t = top("0.2.0");
        let big = vec![0_u8; 300_000];
        let archive = |path: &str| {
            package_tar_gz(
                "0.2.0",
                &[TarItem::File(format!("{t}/{path}"), big.clone(), 0o644)],
            )
        };
        let small = Limits {
            max_entries: 100,
            max_entry_bytes: 100_000,
            max_total_bytes: 10_000_000,
        };
        let total = Limits {
            max_entries: 100,
            max_entry_bytes: 10_000_000,
            max_total_bytes: 200_000,
        };
        let few = Limits {
            max_entries: 3,
            ..Limits::default()
        };
        for (path, limits) in [
            ("app/big.bin", small),
            ("app/big.bin", total),
            ("game/skipped.bin", small),
            ("game/skipped.bin", total),
            ("app/big.bin", few),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("r.tar.gz");
            fs::write(&file, archive(path)).unwrap();
            let result = stage_release_for(
                &file,
                &dir.path().join("s"),
                "0.2.0",
                &limits,
                Platform::LinuxX86_64,
            );
            assert!(result.is_err(), "{path} under {limits:?}");
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("r.tar.gz");
        fs::write(&file, archive("app/big.bin")).unwrap();
        stage_release_for(
            &file,
            &dir.path().join("s"),
            "0.2.0",
            &Limits::default(),
            Platform::LinuxX86_64,
        )
        .expect("the default limits take it");
    }

    /// What `packaging/linux/build-aero.sh` packs, with the same `tar` command, stages: the
    /// system's GNU tar, not this crate's test writer. Linux only (skipped without `tar`).
    #[cfg(target_os = "linux")]
    #[test]
    fn an_archive_packed_by_gnu_tar_like_the_packaging_script_is_staged() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let name = top("0.2.0");
        let payload = dir.path().join(&name);
        fs::create_dir_all(payload.join("app").join("licenses")).unwrap();
        let write = |path: &str, bytes: &[u8], mode: u32| {
            let file = payload.join(path);
            fs::write(&file, bytes).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        };
        write("app/mc-client", b"\x7fELF not really", 0o755);
        write(
            "app/aero-install.json",
            InstallMarker::for_platform("0.2.0", Platform::LinuxX86_64)
                .to_json()
                .as_bytes(),
            0o644,
        );
        write("app/licenses/THIRD-PARTY-NOTICES.txt", b"notices", 0o644);
        write("aero-client", b"#!/bin/sh\n", 0o755);
        write("install-desktop-entry.sh", b"#!/bin/sh\n", 0o755);
        write("aero-client.desktop", b"[Desktop Entry]\n", 0o644);
        write("README.txt", b"readme", 0o644);
        let tarball = dir.path().join(format!("{name}.tar.gz"));
        let packed = std::process::Command::new("tar")
            .args([
                "--sort=name",
                "--owner=0",
                "--group=0",
                "--numeric-owner",
                "-czf",
            ])
            .arg(&tarball)
            .arg("-C")
            .arg(dir.path())
            .arg(&name)
            .status();
        match packed {
            Ok(status) if status.success() => {}
            other => {
                eprintln!("skip: no GNU tar ({other:?})");
                return;
            }
        }
        let staged = stage_release_for(
            &tarball,
            &dir.path().join("staging"),
            "0.2.0",
            &Limits::default(),
            Platform::LinuxX86_64,
        )
        .expect("GNU tar's archive stages");
        assert_eq!(staged.files, 7);
        let mode = |path: &str| {
            fs::metadata(staged.root.join(path))
                .unwrap()
                .permissions()
                .mode()
        };
        assert_ne!(mode("app/mc-client") & 0o100, 0);
        assert_ne!(mode("aero-client") & 0o100, 0);
        assert_eq!(mode("README.txt") & 0o111, 0);
        assert_eq!(
            fs::read(staged.root.join("app/licenses/THIRD-PARTY-NOTICES.txt")).unwrap(),
            b"notices"
        );
    }
}
