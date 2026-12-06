#!/bin/sh
# Build the Linux archive of Aero Client: Aero-Client-<version>-linux-x86_64.tar.gz (and its
# .sha256), in <out-dir> (default: <cargo target dir>/package). Run on x86_64 Linux.
#
#   packaging/linux/build-aero.sh [--quick] [--glibc=<version>] [--test[=<label>]] [--skip-build]
#                                 [out-dir]
#
#   --quick            thin LTO and 16 codegen units instead of the dist profile's fat LTO and
#                      one unit: a faster build that needs less memory, for a local test
#                      package. A release uses the full profile.
#   --glibc=<version>  link against that glibc version (for example 2.28) instead of this
#                      machine's, so the program also starts on distributions that old. Builds
#                      with cargo-zigbuild (`cargo install --locked cargo-zigbuild`) and zig
#                      (`zig` on PATH, or CARGO_ZIGBUILD_ZIG_PATH).
#   --test             a package for testers: "-test" in its name, and the README's section on
#                      what to report back. --test=<label> puts "-<label>" in the name instead
#                      (lower-case letters and digits, for example --test=test2).
#   --skip-build       stage and pack the last build again (with the same --glibc).
#   --update-test-server
#                      (test packages only) a client whose updater can be pointed at a release
#                      server on this computer, AERO_UPDATE_TEST_API=http://127.0.0.1:<port>, to
#                      test updates end to end with a test key. Never for players: a release
#                      package with such a program is refused.
#
# Build-time settings come from the environment, as for the Windows zip (package-aero-client.ps1):
#   AERO_MSA_CLIENT_ID   Microsoft sign-in. Without it the client can't sign in (it says so).
#   AERO_UPDATE_PUBKEY   the updater's public key (crates/mc-update/src/bin/aero-update-sign.rs).
#                        With it the client installs only releases signed with its private key;
#                        without it the client only tells the player about a new version.
#   AERO_UPDATE_SIGN_KEY a release package only: the private key file (aero-update-sign keygen),
#                        which must be AERO_UPDATE_PUBKEY's. The archive is then signed as the
#                        updater needs (Aero-Client-<version>-linux-x86_64.tar.gz.sig beside it,
#                        checked as a client checks it). Keep the key file out of the repository.
#   AERO_DISCORD_APP_ID, AERO_DISCORD_LARGE_IMAGE, AERO_UPDATE_REPO   as on Windows (optional).
#
# Publishing a release: attach the archive, its .sha256 and its .sig to the GitHub release of the
# same version as the Windows files; each client takes only its own platform's files.
#
# Not PGO-optimised (the Windows zip is): the profile training runs on Windows only so far.
#
# The program runs on the glibc it was linked against and newer: the build machine's, or the one
# --glibc names (it is printed, and written to BUILD-INFO.txt and the README). A build on a new
# distribution without --glibc binds new symbol versions (for example glibc 2.43's float math
# functions) and won't start on older ones; with --glibc the script refuses a program that still
# needs a newer glibc than the one asked for. Either way it refuses a program that needs a shared
# library outside glibc, the GCC runtime and ALSA: everything else (Vulkan, X11, Wayland,
# xkbcommon) is loaded at run time, from whatever the desktop has.
#
# The archive holds this project's own files only: the program, two shell scripts, a desktop
# entry template, the logo (SVG), the licences and notices, and a README. No Minecraft file:
# packaging/scripts/verify-payload.ps1 must pass before anything is
# packed. It runs under PowerShell: `pwsh` on Linux, or Windows PowerShell through WSL's interop.
# Every source path is mapped to a neutral name in the program (--remap-path-prefix for Rust,
# -ffile-prefix-map for C), and the program is searched for this PC's folders, user and host name
# before it is staged.
set -eu

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
workspace=$(CDPATH='' cd -- "$here/../.." && pwd -P)
project=$(dirname -- "$workspace")

quick=0
update_test_server=0
skip_build=0
test_build=0
test_label=test
glibc_target=""
out=""
for arg in "$@"; do
  case "$arg" in
    --quick) quick=1 ;;
    --update-test-server) update_test_server=1 ;;
    --skip-build) skip_build=1 ;;
    --test) test_build=1 ;;
    --test=*) test_build=1 test_label=${arg#--test=} ;;
    --glibc=2.[0-9] | --glibc=2.[0-9][0-9]) glibc_target=${arg#--glibc=} ;;
    -*) echo "build-aero.sh: unknown option $arg" >&2; exit 2 ;;
    *) out=$arg ;;
  esac
done

fail() {
  echo "build-aero.sh: $*" >&2
  exit 1
}

case "$test_label" in
  '' | *[!a-z0-9]*) fail "--test=<label> takes lower-case letters and digits (got '$test_label')" ;;
esac
[ "$(uname -s)" = Linux ] || fail "this builds the Linux archive, on Linux"
[ "$(uname -m)" = x86_64 ] || fail "only x86_64 is packaged"
[ "$update_test_server" -eq 0 ] || [ "$test_build" -eq 1 ] ||
  fail "--update-test-server makes a test package only: add --test"

version=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' \
  "$workspace/Cargo.toml" | head -n 1)
[ -n "$version" ] || fail "no [workspace.package] version in $workspace/Cargo.toml"

target_dir=${CARGO_TARGET_DIR:-"$workspace/target"}
mkdir -p "$target_dir"
target_dir=$(CDPATH='' cd -- "$target_dir" && pwd -P)
out=${out:-"$target_dir/package"}
mkdir -p "$out"
out=$(CDPATH='' cd -- "$out" && pwd -P)
name="Aero-Client-$version-linux-x86_64"
[ "$test_build" -eq 0 ] || name="$name-$test_label"
stage="$out/$name"
binary="$target_dir/dist/mc-client"
# With an explicit target, cargo puts the program in a folder of that target's own.
[ -z "$glibc_target" ] || binary="$target_dir/x86_64-unknown-linux-gnu/dist/mc-client"
features="mimalloc"
[ "$update_test_server" -eq 0 ] || features="$features,test-release-server"
cargo_home=${CARGO_HOME:-"$HOME/.cargo"}
rustup_home=${RUSTUP_HOME:-"$HOME/.rustup"}

# Each folder a source path can start with, and the neutral name it gets, shortest folder first:
# rustc and gcc both use the last mapping that matches, so the longest (most specific) wins.
maps=$(
  for pair in "$HOME=~" "$project=project" "$workspace=mc-rs" "$cargo_home=cargo" \
    "$rustup_home=rustup" "$target_dir=target"; do
    folder=${pair%=*}
    printf '%s\t%s\n' "${#folder}" "$pair"
  done | sort -n | cut -f 2-
)
unit=$(printf '\037')
rustflags=""
cflags="${CFLAGS:-}"
while IFS= read -r pair; do
  [ -n "$pair" ] || continue
  rustflags="$rustflags${rustflags:+$unit}--remap-path-prefix=$pair"
  case "$pair" in
    *' '*) ;; # CFLAGS splits at spaces; the search below still checks the program.
    *) cflags="$cflags -ffile-prefix-map=$pair" ;;
  esac
done <<EOF
$maps
EOF
if [ -n "$glibc_target" ]; then
  # The linker checks what the shared libraries it links against need from glibc, but this
  # machine's ALSA library was built for this machine's newer glibc. The player's own ALSA library,
  # built for the player's glibc, is the one that loads: its needs aren't the program's.
  rustflags="$rustflags${rustflags:+$unit}-Clink-arg=-Wl,--allow-shlib-undefined"
fi

# The updater's signing tool (crates/mc-update), built for this machine.
sign_tool() {
  (cd "$workspace" && CARGO_TARGET_DIR="$target_dir" cargo run --quiet --locked -p mc-update \
    --bin aero-update-sign -- "$@")
}
if [ -n "${AERO_UPDATE_SIGN_KEY:-}" ]; then
  # Checked before the long build: the key signs releases, and it must be the key of the public
  # key compiled in. A client with another public key refuses every later release signed with
  # this key, so a mix-up strands its players (changing the key on purpose means changing this).
  [ "$test_build" -eq 0 ] || fail "AERO_UPDATE_SIGN_KEY signs a release; a --test package is not one"
  [ -f "$AERO_UPDATE_SIGN_KEY" ] || fail "no signing key file at AERO_UPDATE_SIGN_KEY"
  [ -n "${AERO_UPDATE_PUBKEY:-}" ] ||
    fail "a signed release needs AERO_UPDATE_PUBKEY (its public key) compiled in"
  signing_public=$(sign_tool pubkey --key "$AERO_UPDATE_SIGN_KEY") ||
    fail "aero-update-sign can't read AERO_UPDATE_SIGN_KEY"
  signing_public=$(printf '%s\n' "$signing_public" | tail -n 1)
  [ "$signing_public" = "$AERO_UPDATE_PUBKEY" ] ||
    fail "AERO_UPDATE_SIGN_KEY is not the key of AERO_UPDATE_PUBKEY"
  echo "updates: this release will be signed; the client installs only signed releases"
elif [ -n "${AERO_UPDATE_PUBKEY:-}" ]; then
  echo "updates: the client installs only signed releases (AERO_UPDATE_PUBKEY is compiled in)"
  [ "$test_build" -eq 1 ] ||
    echo "note: no AERO_UPDATE_SIGN_KEY, so this archive is not signed: clients tell players about it but don't install it" >&2
else
  echo "note: no AERO_UPDATE_PUBKEY, so this client tells players about updates but never installs them" >&2
fi

if [ "$skip_build" -eq 0 ]; then
  if [ -n "${AERO_MSA_CLIENT_ID:-}" ]; then
    echo "sign-in: AERO_MSA_CLIENT_ID is compiled in"
  else
    echo "note: no AERO_MSA_CLIENT_ID, so this build can't sign in to Microsoft accounts" >&2
  fi
  set -- build --locked --profile dist -p mc-client --bin mc-client --no-default-features \
    --features "$features"
  if [ -n "$glibc_target" ]; then
    cargo zigbuild --help >/dev/null 2>&1 ||
      fail "--glibc needs cargo-zigbuild (cargo install --locked cargo-zigbuild) and zig"
    shift
    set -- zigbuild --target "x86_64-unknown-linux-gnu.$glibc_target" "$@"
  fi
  if [ "$quick" -eq 1 ]; then
    set -- "$@" --config 'profile.dist.lto="thin"' --config 'profile.dist.codegen-units=16'
  fi
  echo "building $name ($(date -u +%H:%M:%S) UTC)"
  (
    cd "$workspace"
    CARGO_TARGET_DIR="$target_dir" CARGO_ENCODED_RUSTFLAGS="$rustflags" CFLAGS="$cflags" \
      cargo "$@"
  )
fi
[ -f "$binary" ] || fail "no built program at $binary"

# The oldest glibc the program runs on: the newest symbol version it imports.
glibc=$(objdump -T "$binary" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/^GLIBC_//' |
  sort -t . -k 1,1n -k 2,2n -k 3,3n | tail -n 1)
[ -n "$glibc" ] || fail "can't read the glibc versions the program needs (objdump -T)"
echo "the program needs glibc $glibc or newer"
if [ -n "$glibc_target" ]; then
  older=$(printf '%s\n%s\n' "$glibc" "$glibc_target" | sort -t . -k 1,1n -k 2,2n | head -n 1)
  [ "$older" = "$glibc" ] || fail "built for glibc $glibc_target, but the program needs $glibc"
fi

# The shared libraries the program can't start without. Every desktop distribution has these;
# the rest (the Vulkan loader, X11, Wayland, xkbcommon) is opened at run time.
libraries=$(objdump -p "$binary" | sed -n 's/^ *NEEDED *//p' | sort | tr '\n' ' ' | sed 's/ $//')
echo "the program needs these libraries: $libraries"
echo "and these versions of ALSA's functions: $(objdump -T "$binary" | grep -o 'ALSA_[0-9][0-9a-z.]*' |
  sort -u | tr '\n' ' ')"
for library in $libraries; do
  case "$library" in
    ld-linux-x86-64.so.2 | libc.so.6 | libm.so.6 | libdl.so.2 | libpthread.so.0 | librt.so.1 | \
      libgcc_s.so.1 | libasound.so.2) ;;
    *) fail "the program needs $library, which not every desktop has" ;;
  esac
done

# Players see panic messages, and every byte of the program ships to them: nothing in it may
# name this PC or its owner.
user_name=$(id -un)
host_name=$(hostname)
for needle in "$HOME" "$project" "$workspace" "$cargo_home" "$rustup_home" "$target_dir" \
  "$user_name" "$host_name"; do
  [ "${#needle}" -ge 4 ] || continue
  if grep -a -q -F -- "$needle" "$binary"; then
    fail "the program still names this PC or its owner (a folder, the user or the host name)"
  fi
done

# A program whose updater can be pointed at a test release server (mc-update's
# test-release-server feature: its variable's name is in the program only then) is never
# packed as a release, whatever built it (--skip-build packs the last build).
if grep -a -q -F 'AERO_UPDATE_TEST_API' "$binary"; then
  [ "$test_build" -eq 1 ] && [ "$update_test_server" -eq 1 ] ||
    fail "the program has the update test server (--update-test-server): a --test package only"
  echo "warning: a test client: its updater can be pointed at a release server on this computer"
elif [ "$update_test_server" -eq 1 ]; then
  fail "--update-test-server, but the program has no test server (build it again without --skip-build)"
fi

# The copyright line of the Windows zip's NOTICE (one source for both), and where the source is
# published: the repository the updater reads releases from.
copyright=$(tr -d '\r' < "$project/package-aero-client.ps1" 2>/dev/null |
  sed -n 's/^\(Copyright (C) [0-9][0-9]* .*\)$/\1/p' | head -n 1)
[ -n "$copyright" ] || fail "no copyright line in $project/package-aero-client.ps1"
repo=${AERO_UPDATE_REPO:-$(sed -n 's/^pub const DEFAULT_REPO: &str = "\([^"]*\)";.*/\1/p' \
  "$workspace/crates/mc-update/src/lib.rs" | head -n 1)}
case "$repo" in
  */*) ;;
  *) fail "can't tell the source repository (got '$repo')" ;;
esac

echo "staging $stage"
rm -rf "$stage"
mkdir -p "$stage/app/licenses"
install -m 755 "$binary" "$stage/app/mc-client"
install -m 755 "$here/aero-client" "$stage/aero-client"
install -m 755 "$here/install-desktop-entry.sh" "$stage/install-desktop-entry.sh"
install -m 644 "$here/aero-client.desktop" "$stage/aero-client.desktop"
install -m 644 "$workspace/crates/mc-client/assets/icon/aero-client-logo.svg" \
  "$stage/app/aero-client.svg"
install -m 644 "$workspace/LICENSE" "$stage/app/LICENSE.txt"
install -m 644 "$workspace/crates/mc-ui/assets/fonts/inter/OFL.txt" \
  "$stage/app/licenses/Inter-font-OFL.txt"
# Lines marked @TEST@ are the testers' section: kept (without the mark) in a --test package only.
test_lines='/^@TEST@/d'
[ "$test_build" -eq 0 ] || test_lines='s/^@TEST@//'
# Which distributions have that glibc, in the players' terms.
case "$glibc" in
  2.1[7-9] | 2.2[0-8])
    distros="Ubuntu 20.04, Debian 10, Fedora 29, Mint 20, RHEL 8 or newer, current Arch and Manjaro"
    ;;
  *) distros="only distributions from the last year or so" ;;
esac
sed -e "$test_lines" -e "s|@VERSION@|$version|g" -e "s|@NAME@|$name|g" \
  -e "s|@GLIBC@|$glibc|g" -e "s|@DISTROS@|$distros|g" -e "s|@REPO@|$repo|g" \
  "$here/README.txt" > "$stage/README.txt"
if grep -q '@[A-Z]*@' "$stage/README.txt"; then
  fail "the README still has a placeholder: $(grep -o '@[A-Z]*@' "$stage/README.txt" | head -n 1)"
fi
# The licences of everything compiled into the program, for exactly this target and feature set.
python3 -I "$workspace/packaging/scripts/third_party_notices.py" \
  "$stage/app/licenses/THIRD-PARTY-NOTICES.txt" --target x86_64-unknown-linux-gnu \
  --no-default-features --features "$features"

cat > "$stage/app/NOTICE.txt" <<EOF
Aero Client - NOTICE

Aero Client is an independent client. It is not an official Minecraft product and is not approved
by or associated with Mojang Studios or Microsoft. Minecraft is a trademark of Mojang AB.

$copyright

Aero Client is free software: you can redistribute it and/or modify it under the terms of the GNU
General Public License as published by the Free Software Foundation, either version 3 of the
License, or (at your option) any later version (GPL-3.0-or-later). It comes WITHOUT ANY WARRANTY;
see the licence for details. The licence text is LICENSE.txt in this folder. The source code is
published at https://github.com/$repo.

It contains no Minecraft game files. It reads the Minecraft 1.8.9 files already on your own
computer (in the official launcher's folder, or a folder you choose), and does not copy or share
them. You need your own Minecraft Java Edition account.

Sign-in: you sign in inside the game, on its Accounts screen, with your Microsoft account. The
saved sign-in stays on this computer for your Linux user, outside the game folder. Aero Client
reads no other program's accounts, sends your login only to Microsoft's, Xbox Live's and
Minecraft's own services, and never prints it or writes it to a log.

The title uses the Inter typeface, Copyright 2020 The Inter Project Authors, under the SIL Open
Font License 1.1 (licenses/Inter-font-OFL.txt).

The client also contains open-source Rust libraries. Their licences, notices and attributions are
in licenses/THIRD-PARTY-NOTICES.txt.
EOF

profile="dist"
[ "$quick" -eq 1 ] && profile="dist (thin LTO, 16 codegen units)"
linker="the system's"
if [ -n "$glibc_target" ]; then
  linker="zig $("${CARGO_ZIGBUILD_ZIG_PATH:-zig}" version 2>/dev/null || echo '?'), for glibc $glibc_target"
fi
cat > "$stage/app/BUILD-INFO.txt" <<EOF
# mc-rs build manifest, written by packaging/*/build.*
version: $version
triple: linux-x86_64
profile: $profile
default-features: off
features: $features
linker: $linker
glibc: $glibc
libraries: $libraries
binary: mc-client
binary-bytes: $(wc -c < "$stage/app/mc-client" | tr -d ' ')
binary-sha256: $(sha256sum "$stage/app/mc-client" | cut -d ' ' -f 1)
built-utc: $(date -u +%Y-%m-%dT%H:%M:%SZ)
EOF

# The packaged start's marker (mc_client::packaged): `app/mc-client` started with no arguments
# beside it finds the game files itself, and it is what makes the folder an install the updater
# updates (mc_update::install). Its platform, linux-x86_64, is also in the release asset's name:
# a Linux client takes only Linux archives, a Windows client (windows-x64) only Windows zips.
printf '{\n    "format": 1,\n    "product": "Aero Client",\n    "version": "%s",\n    "platform": "linux-x86_64"\n}\n' \
  "$version" > "$stage/app/aero-install.json"

# One verifier for every platform (a second copy of its rules could drift): PowerShell's.
verify() {
  payload=$1
  shift
  script="$workspace/packaging/scripts/verify-payload.ps1"
  if command -v pwsh >/dev/null 2>&1; then
    pwsh -NoProfile -File "$script" -Payload "$payload" "$@"
    return
  fi
  windows_ps=""
  if command -v wslpath >/dev/null 2>&1; then
    windows_ps=$(command -v powershell.exe 2>/dev/null ||
      wslpath -u 'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe')
  fi
  if [ -n "$windows_ps" ] && [ -x "$windows_ps" ]; then
    "$windows_ps" -NoProfile -ExecutionPolicy Bypass -File "$(wslpath -w "$script")" \
      -Payload "$(wslpath -w "$payload")" "$@"
    return
  fi
  echo "build-aero.sh: no PowerShell to run verify-payload.ps1 (install pwsh, or build in WSL)." >&2
  echo "Refusing to pack an unverified payload: $stage" >&2
  return 1
}
verify "$stage/app" -ExpectBinary mc-client || fail "payload verification failed (app)"
verify "$stage" -ExpectFiles "aero-client,app/mc-client,app/aero-install.json" ||
  fail "payload verification failed (archive)"

tarball="$out/$name.tar.gz"
rm -f "$tarball" "$tarball.sha256" "$tarball.sig"
# No owner names (the files belong to root, by number) and a fixed order.
tar --sort=name --owner=0 --group=0 --numeric-owner -czf "$tarball" -C "$out" "$name"
(cd "$out" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
if [ -n "${AERO_UPDATE_SIGN_KEY:-}" ]; then
  # The updater's signature over the archive's name, version and SHA-256, made after the archive
  # is unpacked the way the Linux client unpacks it; then checked as a client built with
  # AERO_UPDATE_PUBKEY checks it. (The .sha256 is written again, the same.)
  sign_tool sign --key "$AERO_UPDATE_SIGN_KEY" --tar "$tarball" --version "$version" \
    --out "$out" || fail "signing the archive failed"
  sign_tool verify --pubkey "$AERO_UPDATE_PUBKEY" --dir "$out" --version "$version" \
    --platform linux-x86_64 || fail "the archive's signature does not verify"
fi
echo
echo "archive: $tarball ($(du -h "$tarball" | cut -f 1))"
[ ! -f "$tarball.sig" ] || echo "signed: $tarball.sig"
echo "payload: $stage"
