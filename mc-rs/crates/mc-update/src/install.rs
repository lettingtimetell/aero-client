//! Where a portable install keeps what, and how a build knows it is one.
//!
//! ```text
//! Aero Client\
//!   Aero Client.exe           what the player double-clicks: starts app\mc-client.exe, exits
//!   README.txt
//!   app\                      swapped as a whole by an update
//!     mc-client.exe           started with no arguments: the packaged start
//!     aero-install.json       the marker the packaging script writes (InstallMarker)
//!     licenses\ ...
//!   game\                     the player's settings, worlds, logs: never touched
//!   update\                   the updater's own folder, created on first use
//!     state.json              what was checked, offered, staged, tried (crate::state)
//!     download\               the zip while it downloads
//!     staging\<version>\      the extracted release
//!     previous\               the app\ an update replaced (one, for a rollback)
//!     failed\                 an app\ that did not start
//!     helper\                 the copy of the old client that applies an update
//!     update.log              the helper's log
//! ```
//!
//! # Linux
//!
//! The Linux archive (`packaging/linux/build-aero.sh`) has the same layout in the folder it
//! unpacks to (`Aero-Client-<version>-linux-x86_64`, a name an update keeps): `app/mc-client`
//! beside the marker, and next to `app/` the launcher script `aero-client`, the menu entry's
//! installer and template, and the readme ([`Platform::root_files`]). The helper's copy is
//! `update/helper/aero-update-helper`. The marker names the platform (`linux-x86_64`), so a
//! Linux client never installs the Windows zip and a Windows client never the Linux archive.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::error::UpdateError;
use crate::version::Version;

/// The folder that holds the client inside a portable install.
pub const APP_DIR: &str = "app";
/// The client's file name (this build's platform: [`Platform::exe_name`]).
pub const EXE_NAME: &str = Platform::CURRENT.exe_name();
/// The packaging marker's file name, in `app\`.
pub const MARKER_FILE: &str = "aero-install.json";
/// What the player starts, next to `app\`: the windowless starter (`mc-shell`'s
/// `aero-start`), which starts `app\mc-client.exe` and exits.
pub const LAUNCHER_EXE: &str = "Aero Client.exe";
/// The older way to start the client, next to `app\` (it starts `app\mc-client.exe` too).
pub const LAUNCHER_CMD: &str = "Play Aero Client.cmd";
/// Linux: what the player and the menu entry start, next to `app/`: a script that starts
/// `app/mc-client`.
pub const LAUNCHER_SCRIPT: &str = "aero-client";
/// Linux: the script that adds the menu entry, next to `app/`.
pub const DESKTOP_ENTRY_INSTALLER: &str = "install-desktop-entry.sh";
/// Linux: the menu entry's template, next to `app/`.
pub const DESKTOP_ENTRY_TEMPLATE: &str = "aero-client.desktop";
/// The updater's folder, next to `app\`.
pub const UPDATE_DIR: &str = "update";
/// The marker format this build reads and the packaging script writes.
pub const MARKER_FORMAT: u32 = 1;
/// This build's platform's name in the marker ([`Platform::name`]).
pub const PLATFORM: &str = Platform::CURRENT.name();
/// The largest marker read.
const MAX_MARKER_BYTES: u64 = 4096;

/// A platform Aero Client is packaged for: the name its marker and its release asset carry, and
/// the files its package has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    /// The Windows zip (`package-aero-client.ps1`): `Aero Client\app\mc-client.exe`.
    WindowsX64,
    /// The Linux archive (`packaging/linux/build-aero.sh`): `app/mc-client` in the archive's
    /// folder.
    LinuxX86_64,
}

impl Platform {
    /// Every packaged platform.
    pub const ALL: [Platform; 2] = [Platform::WindowsX64, Platform::LinuxX86_64];

    /// The package this build updates itself from: the Linux archive on Linux, the Windows zip
    /// everywhere else (only Windows and x86-64 Linux builds look for an install at all:
    /// [`InstallPaths::detect`]).
    pub const CURRENT: Platform = if cfg!(target_os = "linux") {
        Platform::LinuxX86_64
    } else {
        Platform::WindowsX64
    };

    /// Its name in the marker and in the release asset's name: `windows-x64`, `linux-x86_64`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Platform::WindowsX64 => "windows-x64",
            Platform::LinuxX86_64 => "linux-x86_64",
        }
    }

    /// The platform a marker's `platform` names (`None` for any other text).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Platform> {
        Platform::ALL
            .into_iter()
            .find(|platform| platform.name() == name)
    }

    /// The client's file name in `app`.
    #[must_use]
    pub const fn exe_name(self) -> &'static str {
        match self {
            Platform::WindowsX64 => "mc-client.exe",
            Platform::LinuxX86_64 => "mc-client",
        }
    }

    /// The file name of the helper's copy of the client, in `update/helper`.
    #[must_use]
    pub const fn helper_name(self) -> &'static str {
        match self {
            Platform::WindowsX64 => "aero-update-helper.exe",
            Platform::LinuxX86_64 => "aero-update-helper",
        }
    }

    /// The files next to `app` that an update replaces when its release has them: the starter,
    /// the older `.cmd` and the readme on Windows; the launcher script, the menu entry's
    /// installer and template, and the readme on Linux.
    #[must_use]
    pub const fn root_files(self) -> &'static [&'static str] {
        match self {
            Platform::WindowsX64 => &[LAUNCHER_EXE, LAUNCHER_CMD, "README.txt"],
            Platform::LinuxX86_64 => &[
                LAUNCHER_SCRIPT,
                DESKTOP_ENTRY_INSTALLER,
                DESKTOP_ENTRY_TEMPLATE,
                "README.txt",
            ],
        }
    }

    /// The release asset's name for `version`: `Aero-Client-0.2.0-windows-x64.zip`,
    /// `Aero-Client-0.2.0-linux-x86_64.tar.gz`.
    #[must_use]
    pub fn asset_name(self, version: &Version) -> String {
        match self {
            Platform::WindowsX64 => format!("Aero-Client-{version}-{}.zip", self.name()),
            Platform::LinuxX86_64 => format!("Aero-Client-{version}-{}.tar.gz", self.name()),
        }
    }
}

/// `app\aero-install.json`: written by the packaging script, so only a packaged portable build
/// has it.
///
/// ```json
/// {"format": 1, "product": "Aero Client", "version": "0.1.0", "platform": "windows-x64"}
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallMarker {
    /// [`MARKER_FORMAT`].
    pub format: u32,
    /// [`crate::PRODUCT`].
    pub product: String,
    /// The packaged version.
    pub version: String,
    /// [`Platform::name`]: `windows-x64`, `linux-x86_64`.
    pub platform: String,
}

impl InstallMarker {
    /// The marker for a package of `version` for this build's platform.
    #[must_use]
    pub fn new(version: &str) -> InstallMarker {
        InstallMarker::for_platform(version, Platform::CURRENT)
    }

    /// The marker for a package of `version` for `platform`.
    #[must_use]
    pub fn for_platform(version: &str, platform: Platform) -> InstallMarker {
        InstallMarker {
            format: MARKER_FORMAT,
            product: crate::PRODUCT.to_owned(),
            version: version.to_owned(),
            platform: platform.name().to_owned(),
        }
    }

    /// Read and check a marker file: this format, this product, this build's platform, a
    /// version.
    pub fn read(path: &Path) -> Result<InstallMarker, UpdateError> {
        InstallMarker::read_for(path, Platform::CURRENT)
    }

    /// Read and check a marker file of `platform`'s package.
    pub fn read_for(path: &Path, platform: Platform) -> Result<InstallMarker, UpdateError> {
        let marker = InstallMarker::read_any(path)?;
        if marker.platform != platform.name() {
            return Err(UpdateError::NotPortable(
                "the install marker is for another product, format or platform".to_owned(),
            ));
        }
        Ok(marker)
    }

    /// Read and check a marker file of any packaged platform's package: this format, this
    /// product, a platform of [`Platform::ALL`], a version.
    pub fn read_any(path: &Path) -> Result<InstallMarker, UpdateError> {
        let bytes = read_small(path, MAX_MARKER_BYTES)
            .map_err(|error| UpdateError::io("reading the install marker", error))?;
        // Windows PowerShell's UTF-8 writers put a byte order mark first.
        let json = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        let marker: InstallMarker = serde_json::from_slice(json)
            .map_err(|_| UpdateError::NotPortable("the install marker is malformed".to_owned()))?;
        if marker.format != MARKER_FORMAT
            || marker.product != crate::PRODUCT
            || marker.platform_kind().is_none()
            || crate::version::parse_release_tag(&marker.version).is_none()
        {
            return Err(UpdateError::NotPortable(
                "the install marker is for another product, format or platform".to_owned(),
            ));
        }
        Ok(marker)
    }

    /// The platform it names, if it is a packaged one.
    #[must_use]
    pub fn platform_kind(&self) -> Option<Platform> {
        Platform::from_name(&self.platform)
    }

    /// The marker as the packaging script writes it.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }
}

/// Read at most `cap` bytes of `path` (an error if it is longer).
pub(crate) fn read_small(path: &Path, cap: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(cap + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > cap {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file too large",
        ));
    }
    Ok(bytes)
}

/// The folders of one portable install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPaths {
    /// The `Aero Client` folder.
    pub root: PathBuf,
    /// `app\`.
    pub app: PathBuf,
    /// `update\`.
    pub update: PathBuf,
    /// The marker in `app\`.
    pub marker: InstallMarker,
    /// The platform the marker names: which files the install has.
    pub platform: Platform,
}

impl InstallPaths {
    /// The install this process runs from, if it is a packaged portable one of this build's
    /// platform (Windows, and x86-64 Linux).
    pub fn detect() -> Result<InstallPaths, UpdateError> {
        if !cfg!(any(
            windows,
            all(target_os = "linux", target_arch = "x86_64")
        )) {
            return Err(UpdateError::NotPortable(
                "only the Windows and Linux packages update themselves".to_owned(),
            ));
        }
        let exe = std::env::current_exe()
            .map_err(|error| UpdateError::io("finding the running client", error))?;
        InstallPaths::from_exe(&exe)?.of_this_platform()
    }

    /// `self` if it is this build's platform's package: a client never updates an install of
    /// another platform's package.
    pub fn of_this_platform(self) -> Result<InstallPaths, UpdateError> {
        if self.platform == Platform::CURRENT {
            Ok(self)
        } else {
            Err(UpdateError::NotPortable(
                "the install marker is for another platform".to_owned(),
            ))
        }
    }

    /// The install `exe` belongs to: it must be `<root>\app\<exe>` with the marker beside it.
    pub fn from_exe(exe: &Path) -> Result<InstallPaths, UpdateError> {
        let app = exe
            .parent()
            .ok_or_else(|| UpdateError::NotPortable("the client has no folder".to_owned()))?;
        let in_app = app
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(APP_DIR));
        if !in_app {
            return Err(UpdateError::NotPortable(
                "the client is not in an app folder".to_owned(),
            ));
        }
        let root = app
            .parent()
            .ok_or_else(|| UpdateError::NotPortable("the app folder has no parent".to_owned()))?;
        InstallPaths::at_root(root)
    }

    /// The install in `root`: `root\app\aero-install.json` must exist and be this product's, for
    /// any packaged platform (which one is [`InstallPaths::platform`]; [`InstallPaths::detect`]
    /// and the update helper take only their own).
    ///
    /// What else `root` holds doesn't matter: `Aero Client.exe`, `Play Aero
    /// Client.cmd` (an install from before the starter) or neither (a shortcut that starts
    /// `app\mc-client.exe`). The helper starts the client itself after an update, never a file in
    /// `root`, and an update replaces whichever root files its release brings.
    pub fn at_root(root: &Path) -> Result<InstallPaths, UpdateError> {
        let app = root.join(APP_DIR);
        let marker_path = app.join(MARKER_FILE);
        if !marker_path.is_file() {
            return Err(UpdateError::NotPortable(
                "no install marker (a development build)".to_owned(),
            ));
        }
        let marker = InstallMarker::read_any(&marker_path)?;
        let platform = marker.platform_kind().ok_or_else(|| {
            UpdateError::NotPortable("the install marker names no packaged platform".to_owned())
        })?;
        Ok(InstallPaths {
            root: root.to_path_buf(),
            app,
            update: root.join(UPDATE_DIR),
            marker,
            platform,
        })
    }

    /// `app\mc-client.exe` (Linux: `app/mc-client`).
    #[must_use]
    pub fn exe(&self) -> PathBuf {
        self.app.join(self.platform.exe_name())
    }

    /// What the player starts next to `app`: `Aero Client.exe` (Linux: the script
    /// `aero-client`).
    #[must_use]
    pub fn launcher_exe(&self) -> PathBuf {
        self.root.join(match self.platform {
            Platform::WindowsX64 => LAUNCHER_EXE,
            Platform::LinuxX86_64 => LAUNCHER_SCRIPT,
        })
    }

    /// `Play Aero Client.cmd` (Windows installs only).
    #[must_use]
    pub fn launcher_cmd(&self) -> PathBuf {
        self.root.join(LAUNCHER_CMD)
    }

    /// `update\state.json`.
    #[must_use]
    pub fn state_file(&self) -> PathBuf {
        self.update.join("state.json")
    }

    /// `update\download\`.
    #[must_use]
    pub fn download_dir(&self) -> PathBuf {
        self.update.join("download")
    }

    /// `update\staging\`.
    #[must_use]
    pub fn staging_root(&self) -> PathBuf {
        self.update.join("staging")
    }

    /// `update\staging\<version>\`: `version` is a parsed semver string, so it is a plain name.
    #[must_use]
    pub fn staging_dir(&self, version: &str) -> PathBuf {
        self.staging_root().join(version)
    }

    /// The extracted release's `Aero Client` folder in [`InstallPaths::staging_dir`].
    #[must_use]
    pub fn staged_root(&self, version: &str) -> PathBuf {
        self.staging_dir(version).join(crate::stage::TOP_DIR)
    }

    /// The extracted release's client: `app\mc-client.exe` in [`InstallPaths::staged_root`].
    #[must_use]
    pub fn staged_exe(&self, version: &str) -> PathBuf {
        self.staged_root(version)
            .join(APP_DIR)
            .join(self.platform.exe_name())
    }

    /// `update\previous\`.
    #[must_use]
    pub fn previous_dir(&self) -> PathBuf {
        self.update.join("previous")
    }

    /// `update\failed\`.
    #[must_use]
    pub fn failed_dir(&self) -> PathBuf {
        self.update.join("failed")
    }

    /// `update\helper\`.
    #[must_use]
    pub fn helper_dir(&self) -> PathBuf {
        self.update.join("helper")
    }

    /// The helper's copy of the old client.
    #[must_use]
    pub fn helper_exe(&self) -> PathBuf {
        self.helper_dir().join(self.platform.helper_name())
    }

    /// `update\update.log`.
    #[must_use]
    pub fn log_file(&self) -> PathBuf {
        self.update.join("update.log")
    }
}

/// The portable install this process runs from, detected once (`None` for every development
/// build, after one file check).
pub fn portable_install() -> Option<&'static InstallPaths> {
    static INSTALL: OnceLock<Option<InstallPaths>> = OnceLock::new();
    INSTALL
        .get_or_init(|| match InstallPaths::detect() {
            Ok(paths) => {
                if paths.marker.version != crate::CURRENT_VERSION {
                    tracing::warn!(
                        marker = %paths.marker.version,
                        build = crate::CURRENT_VERSION,
                        "the install marker names another version than this build"
                    );
                }
                Some(paths)
            }
            Err(error) => {
                tracing::debug!(%error, "updates off");
                None
            }
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{fake_install, fake_install_for};

    #[test]
    fn a_packaged_layout_is_detected_from_its_exe() {
        let dir = tempfile::tempdir().unwrap();
        let paths = fake_install(dir.path(), "0.1.0");
        let found = InstallPaths::from_exe(&paths.exe()).unwrap();
        assert_eq!(found, paths);
        assert_eq!(found.marker.version, "0.1.0");
        assert_eq!(found.update, dir.path().join("Aero Client").join("update"));
    }

    /// A copy installed by Aero-Client-Setup.exe (packaging/aero/installer):
    /// the same layout, in `%LOCALAPPDATA%\Programs\Aero Client`, plus the uninstaller's files
    /// next to `app\` and the shortcuts' icon in it. It is a packaged install like an unzipped
    /// one, and an update from a release zip swaps `app\` (the icon with it) while the
    /// uninstaller's files and `game\` stay where they are.
    #[test]
    fn a_copy_installed_by_setup_is_detected_and_updated_like_an_unzipped_one() {
        let dir = tempfile::tempdir().unwrap();
        let programs = dir.path().join("AppData").join("Local").join("Programs");
        let paths = fake_install(&programs, "0.1.0");
        std::fs::write(paths.app.join("aero-client.ico"), "icon 0.1.0").unwrap();
        std::fs::write(paths.root.join("unins000.exe"), "uninstaller").unwrap();
        std::fs::write(paths.root.join("unins000.dat"), "uninstall log").unwrap();
        std::fs::create_dir_all(paths.root.join("game")).unwrap();
        std::fs::write(paths.root.join("game").join("options.txt"), "mine").unwrap();

        let found = InstallPaths::from_exe(&paths.exe()).unwrap();
        assert_eq!(found, paths);
        assert_eq!(found.root, programs.join("Aero Client"));
        assert_eq!(found.update, programs.join("Aero Client").join(UPDATE_DIR));

        let zip = dir.path().join("release.zip");
        let icon = crate::tests::ZipItem::file("Aero Client/app/aero-client.ico", b"icon 0.2.0");
        std::fs::write(&zip, crate::tests::package_zip("0.2.0", &[icon])).unwrap();
        let limits = crate::stage::Limits::default();
        let staged =
            crate::stage::stage_release(&zip, &paths.staging_dir("0.2.0"), "0.2.0", &limits)
                .unwrap();
        crate::swap::swap_in(&paths, &staged.root).unwrap();

        let read = |path: &Path| std::fs::read_to_string(path).unwrap();
        assert_eq!(read(&paths.exe()), "exe 0.2.0");
        assert_eq!(
            read(&paths.app.join("aero-client.ico")),
            "icon 0.2.0",
            "the shortcuts' icon comes with the new app"
        );
        assert_eq!(read(&paths.root.join("unins000.exe")), "uninstaller");
        assert_eq!(read(&paths.root.join("unins000.dat")), "uninstall log");
        assert_eq!(read(&paths.root.join("game").join("options.txt")), "mine");
        let updated = InstallPaths::from_exe(&paths.exe()).unwrap();
        assert_eq!(
            updated.marker.version, "0.2.0",
            "what the launcher shows in Settings"
        );
    }

    #[test]
    fn development_layouts_are_not_portable() {
        let dir = tempfile::tempdir().unwrap();
        // target\debug\mc-client.exe: not in app\.
        let exe = dir.path().join("target").join("debug").join(EXE_NAME);
        assert!(InstallPaths::from_exe(&exe).is_err());
        // app\ without a marker.
        let paths = fake_install(dir.path(), "0.1.0");
        std::fs::remove_file(paths.app.join(MARKER_FILE)).unwrap();
        assert!(InstallPaths::from_exe(&paths.exe()).is_err());
        // The marker in a folder that isn't called app.
        let other = tempfile::tempdir().unwrap();
        let bin = other.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(MARKER_FILE), InstallMarker::new("0.1.0").to_json()).unwrap();
        assert!(InstallPaths::from_exe(&bin.join(EXE_NAME)).is_err());
    }

    /// Whatever starts the client sits next to `app\`: the starter `Aero
    /// Client.exe`, the older `Play Aero Client.cmd`, both, or neither (an installed copy's
    /// shortcut starts `app\mc-client.exe` itself). The marker alone makes the install, since the
    /// helper starts `app\mc-client.exe` after an update and needs nothing else.
    #[test]
    fn an_install_is_found_by_its_marker_whatever_starts_it() {
        for (exe, cmd) in [(true, true), (true, false), (false, true), (false, false)] {
            let dir = tempfile::tempdir().unwrap();
            let paths = fake_install(dir.path(), "0.1.0");
            if !exe {
                std::fs::remove_file(paths.launcher_exe()).unwrap();
            }
            if !cmd {
                std::fs::remove_file(paths.launcher_cmd()).unwrap();
            }
            let found = InstallPaths::from_exe(&paths.exe()).expect("an install");
            assert_eq!(found, paths, "starter {exe}, cmd {cmd}");
            assert_eq!(found.launcher_exe(), found.root.join("Aero Client.exe"));
            assert!(
                !found.app.join("launcher.ps1").exists(),
                "no PowerShell launcher in a package any more"
            );
        }
    }

    #[test]
    fn markers_for_other_products_formats_or_platforms_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(MARKER_FILE);
        let good = InstallMarker::new("0.1.0");
        std::fs::write(&path, good.to_json()).unwrap();
        assert_eq!(InstallMarker::read(&path).unwrap(), good);
        for bad in [
            InstallMarker {
                format: 2,
                ..good.clone()
            },
            InstallMarker {
                product: "Other".to_owned(),
                ..good.clone()
            },
            InstallMarker {
                platform: "linux-x64".to_owned(),
                ..good.clone()
            },
            InstallMarker {
                version: "next".to_owned(),
                ..good.clone()
            },
        ] {
            std::fs::write(&path, bad.to_json()).unwrap();
            assert!(InstallMarker::read(&path).is_err(), "{bad:?}");
        }
        std::fs::write(&path, "{not json").unwrap();
        assert!(InstallMarker::read(&path).is_err());
        // What the Windows packaging script writes (PowerShell's ConvertTo-Json layout), with or
        // without a byte order mark.
        let script = "{\r\n    \"format\":  1,\r\n    \"product\":  \"Aero Client\",\r\n    \
                      \"version\":  \"0.1.0\",\r\n    \"platform\":  \"windows-x64\"\r\n}";
        let with_bom = [b"\xEF\xBB\xBF".as_slice(), script.as_bytes()].concat();
        let windows = InstallMarker::for_platform("0.1.0", Platform::WindowsX64);
        for bytes in [script.as_bytes().to_vec(), with_bom] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(
                InstallMarker::read_for(&path, Platform::WindowsX64).unwrap(),
                windows
            );
        }
        // What the Linux packaging script writes (build-aero.sh's printf).
        std::fs::write(
            &path,
            "{\n    \"format\": 1,\n    \"product\": \"Aero Client\",\n    \"version\": \"0.1.0\",\n    \
             \"platform\": \"linux-x86_64\"\n}\n",
        )
        .unwrap();
        assert_eq!(
            InstallMarker::read_for(&path, Platform::LinuxX86_64).unwrap(),
            InstallMarker::for_platform("0.1.0", Platform::LinuxX86_64)
        );
        std::fs::write(&path, vec![b' '; 5000]).unwrap();
        assert!(InstallMarker::read(&path).is_err(), "too large");
    }

    #[test]
    fn each_platform_names_its_files_and_its_release_asset() {
        let version = Version::new(0, 2, 0);
        let windows = Platform::WindowsX64;
        assert_eq!(windows.name(), "windows-x64");
        assert_eq!(windows.exe_name(), "mc-client.exe");
        assert_eq!(windows.helper_name(), "aero-update-helper.exe");
        assert_eq!(
            windows.root_files(),
            ["Aero Client.exe", "Play Aero Client.cmd", "README.txt"]
        );
        assert_eq!(
            windows.asset_name(&version),
            "Aero-Client-0.2.0-windows-x64.zip"
        );
        let linux = Platform::LinuxX86_64;
        assert_eq!(linux.name(), "linux-x86_64");
        assert_eq!(linux.exe_name(), "mc-client");
        assert_eq!(linux.helper_name(), "aero-update-helper");
        assert_eq!(
            linux.root_files(),
            [
                "aero-client",
                "install-desktop-entry.sh",
                "aero-client.desktop",
                "README.txt"
            ]
        );
        assert_eq!(
            linux.asset_name(&version),
            "Aero-Client-0.2.0-linux-x86_64.tar.gz"
        );
        for platform in Platform::ALL {
            assert_eq!(Platform::from_name(platform.name()), Some(platform));
        }
        for other in ["", "linux-x64", "Windows-x64", "linux-aarch64", "macos"] {
            assert_eq!(Platform::from_name(other), None, "{other}");
        }
        // This build's own: what its marker says and which asset it downloads.
        let expected = if cfg!(target_os = "linux") {
            linux
        } else {
            windows
        };
        assert_eq!(Platform::CURRENT, expected);
        assert_eq!(PLATFORM, expected.name());
        assert_eq!(EXE_NAME, expected.exe_name());
        assert_eq!(InstallMarker::new("0.1.0").platform, expected.name());
    }

    #[test]
    fn a_linux_install_is_found_with_its_own_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = fake_install_for(dir.path(), "0.1.0", Platform::LinuxX86_64);
        let found = InstallPaths::from_exe(&paths.app.join("mc-client")).unwrap();
        assert_eq!(found, paths);
        assert_eq!(found.platform, Platform::LinuxX86_64);
        assert_eq!(found.exe(), found.app.join("mc-client"));
        assert_eq!(found.launcher_exe(), found.root.join("aero-client"));
        assert_eq!(
            found.helper_exe(),
            found.update.join("helper").join("aero-update-helper")
        );
        assert_eq!(
            found.staged_exe("0.2.0"),
            found
                .update
                .join("staging")
                .join("0.2.0")
                .join("Aero Client")
                .join("app")
                .join("mc-client")
        );
    }

    /// The platform marker keeps the two packages apart: an install is found whatever its
    /// platform (so tests and tools can look at either), but only one of this build's own
    /// platform is this build's to update.
    #[test]
    fn an_install_of_another_platforms_package_is_never_this_builds() {
        let dir = tempfile::tempdir().unwrap();
        for platform in Platform::ALL {
            let paths = fake_install_for(&dir.path().join(platform.name()), "0.1.0", platform);
            let marker = paths.app.join(MARKER_FILE);
            assert!(InstallMarker::read_any(&marker).is_ok());
            for other in Platform::ALL {
                assert_eq!(
                    InstallMarker::read_for(&marker, other).is_ok(),
                    other == platform,
                    "{platform:?} marker read as {other:?}"
                );
            }
            assert_eq!(
                paths.clone().of_this_platform().is_ok(),
                platform == Platform::CURRENT,
                "{platform:?}"
            );
        }
    }
}
