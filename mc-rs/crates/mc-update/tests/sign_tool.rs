//! `aero-update-sign` end to end, with a throwaway key made in a temporary folder (never a real
//! signing key): keygen, sign, verify, and what it refuses.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output};

use mc_update::install::{InstallMarker, Platform};
use mc_update::verify;

fn tool(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_aero-update-sign"))
        .args(args)
        .output()
        .expect("run aero-update-sign")
}

fn text(path: &Path) -> &str {
    path.to_str().expect("UTF-8 temp path")
}

/// A packaged zip of `version`, laid out as `package-aero-client.ps1` makes it.
fn package(path: &Path, version: &str) {
    let mut writer = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let marker = InstallMarker::for_platform(version, Platform::WindowsX64).to_json();
    for (name, bytes) in [
        (
            "Aero Client\\Aero Client.exe",
            b"MZ fake starter".as_slice(),
        ),
        ("Aero Client\\Play Aero Client.cmd", b"@echo off".as_slice()),
        ("Aero Client\\README.txt", b"readme".as_slice()),
        (
            "Aero Client\\app\\mc-client.exe",
            b"MZ fake client".as_slice(),
        ),
        ("Aero Client\\app\\aero-install.json", marker.as_bytes()),
    ] {
        writer.start_file(name, options).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
}

#[test]
fn keygen_sign_and_verify_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("throwaway.pk8");
    let made = tool(&["keygen", "--out", text(&key)]);
    assert!(made.status.success(), "{made:?}");
    let stdout = String::from_utf8_lossy(&made.stdout);
    let public = stdout
        .lines()
        .last()
        .expect("the public key line")
        .trim()
        .to_owned();
    let public_key = verify::parse_public_key(&public).expect("a 32-byte base64 key");
    // Never overwrites a key.
    assert!(!tool(&["keygen", "--out", text(&key)]).status.success());
    // `pubkey` prints the same key.
    let again = tool(&["pubkey", "--key", text(&key)]);
    assert_eq!(String::from_utf8_lossy(&again.stdout).trim(), public);

    let zip = dir.path().join("Aero Client.zip");
    package(&zip, "0.2.0");
    let out = dir.path().join("upload");
    let signed = tool(&[
        "sign",
        "--key",
        text(&key),
        "--zip",
        text(&zip),
        "--version",
        "0.2.0",
        "--out",
        text(&out),
    ]);
    assert!(signed.status.success(), "{signed:?}");
    let name = "Aero-Client-0.2.0-windows-x64.zip";
    let asset = out.join(name);
    let sha256 = verify::sha256_file(&asset).unwrap();
    assert_eq!(
        sha256,
        verify::sha256_file(&zip).unwrap(),
        "the zip, renamed"
    );
    let sidecar = std::fs::read(out.join(format!("{name}.sha256"))).unwrap();
    assert_eq!(
        verify::parse_sha256_sidecar(&sidecar, name).unwrap(),
        sha256
    );
    // The signature is what the client checks: over the asset name, version and hash.
    let signature =
        verify::parse_signature(&std::fs::read(out.join(format!("{name}.sig"))).unwrap()).unwrap();
    let message = verify::signed_message(name, "0.2.0", &sha256);
    verify::verify_signature(&public_key, message.as_bytes(), &signature).expect("verifies");
    let other = verify::signed_message(name, "0.3.0", &sha256);
    assert!(verify::verify_signature(&public_key, other.as_bytes(), &signature).is_err());

    let checked = tool(&[
        "verify",
        "--pubkey",
        &public,
        "--dir",
        text(&out),
        "--version",
        "0.2.0",
    ]);
    assert!(checked.status.success(), "{checked:?}");
    // A changed zip no longer verifies.
    let mut bytes = std::fs::read(&asset).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    std::fs::write(&asset, bytes).unwrap();
    let tampered = tool(&[
        "verify",
        "--pubkey",
        &public,
        "--dir",
        text(&out),
        "--version",
        "0.2.0",
    ]);
    assert!(!tampered.status.success());
}

#[test]
fn sign_refuses_a_zip_that_is_not_the_named_release() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("Aero Client.zip");
    package(&zip, "0.2.0");
    let out = dir.path().join("upload");
    // The marker inside says 0.2.0.
    let wrong = tool(&[
        "sign",
        "--unsigned",
        "--zip",
        text(&zip),
        "--version",
        "0.3.0",
        "--out",
        text(&out),
    ]);
    assert!(!wrong.status.success());
    assert!(!out.exists(), "nothing written");
    // Prerelease versions are not releases.
    let pre = tool(&[
        "sign",
        "--unsigned",
        "--zip",
        text(&zip),
        "--version",
        "0.2.0-beta.1",
        "--out",
        text(&out),
    ]);
    assert!(!pre.status.success());
    // Unsigned: the zip and its .sha256, no .sig.
    let unsigned = tool(&[
        "sign",
        "--unsigned",
        "--zip",
        text(&zip),
        "--version",
        "0.2.0",
        "--out",
        text(&out),
    ]);
    assert!(unsigned.status.success(), "{unsigned:?}");
    assert!(out.join("Aero-Client-0.2.0-windows-x64.zip").is_file());
    assert!(out
        .join("Aero-Client-0.2.0-windows-x64.zip.sha256")
        .is_file());
    assert!(!out.join("Aero-Client-0.2.0-windows-x64.zip.sig").exists());
    // Both or neither of --key and --unsigned is a usage error.
    assert!(!tool(&[
        "sign",
        "--zip",
        text(&zip),
        "--version",
        "0.2.0",
        "--out",
        text(&out)
    ])
    .status
    .success());
}

/// A Linux archive of `version` whose marker names `marker_platform`, laid out as
/// `packaging/linux/build-aero.sh` packs it (GNU tar's headers, one folder named after the
/// release), written by a minimal tar writer here.
fn linux_archive(path: &Path, version: &str, marker_platform: Platform) {
    let top = format!("Aero-Client-{version}-linux-x86_64");
    let marker = InstallMarker::for_platform(version, marker_platform).to_json();
    let entries: [(String, Vec<u8>, u32, u8); 6] = [
        (format!("{top}/"), Vec::new(), 0o755, b'5'),
        (
            format!("{top}/aero-client"),
            b"#!/bin/sh\n".to_vec(),
            0o755,
            b'0',
        ),
        (format!("{top}/README.txt"), b"readme".to_vec(), 0o644, b'0'),
        (format!("{top}/app/"), Vec::new(), 0o755, b'5'),
        (
            format!("{top}/app/mc-client"),
            b"\x7fELF fake client".to_vec(),
            0o755,
            b'0',
        ),
        (
            format!("{top}/app/aero-install.json"),
            marker.into_bytes(),
            0o644,
            b'0',
        ),
    ];
    let mut tar = Vec::new();
    for (name, bytes, mode, typeflag) in entries {
        let mut header = [0_u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(format!("{mode:07o}\0").as_bytes());
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(format!("{:011o}\0", bytes.len()).as_bytes());
        header[136..148].copy_from_slice(b"15000000000\0");
        header[156] = typeflag;
        header[257..265].copy_from_slice(b"ustar  \0");
        header[148..156].fill(b' ');
        let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        tar.extend_from_slice(&header);
        tar.extend_from_slice(&bytes);
        tar.resize(tar.len().div_ceil(512) * 512, 0);
    }
    tar.extend_from_slice(&[0; 1024]);
    let mut gzip = flate2::write::GzEncoder::new(
        std::fs::File::create(path).unwrap(),
        flate2::Compression::default(),
    );
    gzip.write_all(&tar).unwrap();
    gzip.finish().unwrap();
}

fn public_key_of(made: &Output) -> String {
    String::from_utf8_lossy(&made.stdout)
        .lines()
        .last()
        .expect("the public key line")
        .trim()
        .to_owned()
}

#[test]
fn the_linux_archive_is_signed_and_verified_the_same_way() {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("throwaway.pk8");
    let made = tool(&["keygen", "--out", text(&key)]);
    assert!(made.status.success(), "{made:?}");
    let public = public_key_of(&made);
    let public_key = verify::parse_public_key(&public).unwrap();
    let name = "Aero-Client-0.2.0-linux-x86_64.tar.gz";

    // Signed where the packaging script wrote it, under its release name already: the archive
    // is not copied onto itself (that would empty it).
    let archive = dir.path().join(name);
    linux_archive(&archive, "0.2.0", Platform::LinuxX86_64);
    let original = std::fs::read(&archive).unwrap();
    let sign_into = |out: &Path| {
        tool(&[
            "sign",
            "--key",
            text(&key),
            "--tar",
            text(&archive),
            "--version",
            "0.2.0",
            "--out",
            text(out),
        ])
    };
    let signed = sign_into(dir.path());
    assert!(signed.status.success(), "{signed:?}");
    assert_eq!(std::fs::read(&archive).unwrap(), original, "untouched");
    let sha256 = verify::sha256_file(&archive).unwrap();
    let sidecar = std::fs::read(dir.path().join(format!("{name}.sha256"))).unwrap();
    assert_eq!(
        verify::parse_sha256_sidecar(&sidecar, name).unwrap(),
        sha256
    );
    let signature =
        verify::parse_signature(&std::fs::read(dir.path().join(format!("{name}.sig"))).unwrap())
            .unwrap();
    let message = verify::signed_message(name, "0.2.0", &sha256);
    verify::verify_signature(&public_key, message.as_bytes(), &signature).expect("verifies");
    // The same bytes under the Windows zip's name: a different signed text.
    let as_zip = verify::signed_message("Aero-Client-0.2.0-windows-x64.zip", "0.2.0", &sha256);
    assert!(verify::verify_signature(&public_key, as_zip.as_bytes(), &signature).is_err());
    let check = |platform: Option<&str>, folder: &Path| {
        let mut args = vec![
            "verify",
            "--pubkey",
            public.as_str(),
            "--dir",
            text(folder),
            "--version",
            "0.2.0",
        ];
        if let Some(platform) = platform {
            args.extend(["--platform", platform]);
        }
        tool(&args).status.success()
    };
    assert!(check(Some("linux-x86_64"), dir.path()));
    assert!(!check(None, dir.path()), "no Windows zip there");
    assert!(!check(Some("linux-x64"), dir.path()), "not a platform");

    // Signed into another folder: copied under its release name.
    let out = dir.path().join("upload");
    let signed = sign_into(&out);
    assert!(signed.status.success(), "{signed:?}");
    assert_eq!(std::fs::read(out.join(name)).unwrap(), original);
    assert!(check(Some("linux-x86_64"), &out));
    // A changed archive no longer verifies.
    let mut bytes = original.clone();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    std::fs::write(out.join(name), bytes).unwrap();
    assert!(!check(Some("linux-x86_64"), &out));
}

#[test]
fn sign_refuses_an_archive_that_is_not_the_named_linux_release() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("upload");
    let sign = |kind: &str, file: &Path, version: &str| {
        tool(&[
            "sign",
            "--unsigned",
            kind,
            text(file),
            "--version",
            version,
            "--out",
            text(&out),
        ])
        .status
        .success()
    };
    let linux = dir.path().join("linux.tar.gz");
    linux_archive(&linux, "0.2.0", Platform::LinuxX86_64);
    let windows_marker = dir.path().join("windows-marker.tar.gz");
    linux_archive(&windows_marker, "0.2.0", Platform::WindowsX64);
    let zip = dir.path().join("Aero Client.zip");
    package(&zip, "0.2.0");
    assert!(!sign("--tar", &linux, "0.3.0"), "the marker says 0.2.0");
    assert!(!sign("--tar", &windows_marker, "0.2.0"), "a Windows marker");
    assert!(
        !sign("--tar", &zip, "0.2.0"),
        "a zip is not a Linux archive"
    );
    assert!(
        !sign("--zip", &linux, "0.2.0"),
        "nor the archive a Windows zip"
    );
    assert!(!out.exists(), "nothing written");
    // Both --zip and --tar: a usage error.
    assert!(!tool(&[
        "sign",
        "--unsigned",
        "--zip",
        text(&zip),
        "--tar",
        text(&linux),
        "--version",
        "0.2.0",
        "--out",
        text(&out),
    ])
    .status
    .success());
    // Unsigned: the archive and its .sha256, no .sig.
    assert!(sign("--tar", &linux, "0.2.0"));
    assert!(out.join("Aero-Client-0.2.0-linux-x86_64.tar.gz").is_file());
    assert!(out
        .join("Aero-Client-0.2.0-linux-x86_64.tar.gz.sha256")
        .is_file());
    assert!(!out
        .join("Aero-Client-0.2.0-linux-x86_64.tar.gz.sig")
        .exists());
}
