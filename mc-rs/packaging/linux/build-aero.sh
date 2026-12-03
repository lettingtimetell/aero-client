#!/bin/sh
# Build the Linux archive of Aero Client: Aero-Client-<version>-linux-x86_64.tar.gz (and its
# .sha256), in <out-dir> (default: <cargo target dir>/package). Run on x86_64 Linux.
#
#   packaging/linux/build-aero.sh [--quick] [--skip-build] [out-dir]
#
#   --quick       thin LTO and 16 codegen units instead of the dist profile's fat LTO and one
#                 unit: a faster build that needs less memory, for a local test package. A
#                 release uses the full profile.
#   --skip-build  stage and pack the last build again.
#
# Build-time settings come from the environment, as for the Windows zip (package-aero-client.ps1):
#   AERO_MSA_CLIENT_ID   Microsoft sign-in. Without it the client can't sign in (it says so).
#   AERO_UPDATE_PUBKEY   the updater's key. The Linux client doesn't update itself; set it anyway
#                        to keep the two builds alike.
#   AERO_DISCORD_APP_ID, AERO_DISCORD_LARGE_IMAGE, AERO_UPDATE_REPO   as on Windows (optional).
#
# Not PGO-optimised (the Windows zip is): the profile training runs on Windows only so far.
#
# The program runs on the glibc it was linked against and newer: the build machine's (it is
# printed, and written to BUILD-INFO.txt and the README). Build a release on the oldest
# distribution it should support (a container works); a build on a new distribution binds new
# symbol versions (for example glibc 2.43's float math functions) and won't start on older ones.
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
skip_build=0
out=""
for arg in "$@"; do
  case "$arg" in
    --quick) quick=1 ;;
    --skip-build) skip_build=1 ;;
    -*) echo "build-aero.sh: unknown option $arg" >&2; exit 2 ;;
    *) out=$arg ;;
  esac
done

fail() {
  echo "build-aero.sh: $*" >&2
  exit 1
}

[ "$(uname -s)" = Linux ] || fail "this builds the Linux archive, on Linux"
[ "$(uname -m)" = x86_64 ] || fail "only x86_64 is packaged"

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
stage="$out/$name"
binary="$target_dir/dist/mc-client"
features="mimalloc"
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

if [ "$skip_build" -eq 0 ]; then
  if [ -n "${AERO_MSA_CLIENT_ID:-}" ]; then
    echo "sign-in: AERO_MSA_CLIENT_ID is compiled in"
  else
    echo "note: no AERO_MSA_CLIENT_ID, so this build can't sign in to Microsoft accounts" >&2
  fi
  set -- build --locked --profile dist -p mc-client --bin mc-client --no-default-features \
    --features "$features"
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
sed -e "s|@VERSION@|$version|g" -e "s|@GLIBC@|$glibc|g" -e "s|@REPO@|$repo|g" \
  "$here/README.txt" > "$stage/README.txt"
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
cat > "$stage/app/BUILD-INFO.txt" <<EOF
# mc-rs build manifest, written by packaging/*/build.*
version: $version
triple: linux-x86_64
profile: $profile
default-features: off
features: $features
glibc: $glibc
binary: mc-client
binary-bytes: $(wc -c < "$stage/app/mc-client" | tr -d ' ')
binary-sha256: $(sha256sum "$stage/app/mc-client" | cut -d ' ' -f 1)
built-utc: $(date -u +%Y-%m-%dT%H:%M:%SZ)
EOF

# The packaged start's marker (mc_client::packaged): `app/mc-client` started with no arguments
# beside it finds the game files itself. The updater refuses a marker for another platform than
# its own, so this one never starts an update.
printf '{\n    "format": 1,\n    "product": "Aero Client",\n    "version": "%s",\n    "platform": "linux-x64"\n}\n' \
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
rm -f "$tarball" "$tarball.sha256"
# No owner names (the files belong to root, by number) and a fixed order.
tar --sort=name --owner=0 --group=0 --numeric-owner -czf "$tarball" -C "$out" "$name"
(cd "$out" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
echo
echo "archive: $tarball ($(du -h "$tarball" | cut -f 1))"
echo "payload: $stage"
