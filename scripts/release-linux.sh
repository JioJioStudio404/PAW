#!/usr/bin/env bash
# Linux amd64 release build: Full + Lite (deb + rpm + AppImage each).
#
# Called by the CircleCI job `release-build-linux` (tag release and rehearsal alike), which runs on
# the Ubuntu 22.04 **machine** image on purpose: the old workflow built on ubuntu-22.04, and cimg
# docker images follow the newest LTS — building there would silently raise the glibc our users
# need. The GLIBC gate below makes that a red build instead of a user report.
#
# Preconditions: release-assets/ (the one Geo snapshot), job-level JJP_BUNDLE_PLATFORM=linux-amd64
# and JJP_GEO_SNAPSHOT_DIR=release-assets (V7 S1), Rust 1.92, Node 24, pnpm, the Tauri apt deps plus
# rpm/cpio, `pnpm install` done.
# Output: unsigned/linux-amd64/ (7 artifacts + build-artifacts.json).
#
# check:release-workflow audits this file; keep each content gate on ONE literal line.
set -euo pipefail
# `set -x` is load-bearing: the 2026-07-30 rehearsal died inside the Linux collect step with ZERO
# diagnostics (the only line was the deb gate's own OK, then exit 1) and cost a whole blind round.
set -x

cd "$(dirname "$0")/.."
repo="$PWD"
test "${JJP_BUNDLE_PLATFORM:-}" = linux-amd64
test "${JJP_GEO_SNAPSHOT_DIR:-}" = release-assets
test -s release-assets/assets.snapshot.json

# Oldest glibc we promise (Ubuntu 22.04 / Debian 12). README states the same number.
GLIBC_BASELINE=2.35
export APPIMAGE_EXTRACT_AND_RUN=1 # linuxdeploy is itself an AppImage; do not depend on FUSE

dist="$repo/unsigned/linux-amd64"
work="$repo/target/release-inspect/linux-amd64"
rm -rf "$dist" "$work"
mkdir -p "$dist" "$work"

build_flavor() {
  local flavor="$1"
  # ABSOLUTE target dir — the relative form resolved against two bases in the 2026-07-30 rehearsal.
  export CARGO_TARGET_DIR="$repo/target/release/linux-amd64/$flavor"
  node packages/scripts/prepare-bundle.js --flavor "$flavor" --platform linux-amd64 --snapshot-dir release-assets
  pnpm --filter @jiojiopaw/desktop tauri build

  # ⛔ glibc baseline gate (see header).
  local max
  max="$(objdump -T "$CARGO_TARGET_DIR/release/jiojiopaw" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -V | tail -n1)"
  test -n "$max"
  if [ "$(printf '%s\n%s\n' "$max" "$GLIBC_BASELINE" | sort -V | tail -n1)" != "$GLIBC_BASELINE" ]; then
    echo "⛔ jiojiopaw needs GLIBC_$max, above the promised baseline $GLIBC_BASELINE"
    exit 1
  fi
  echo "GLIBC_MAX=$max (baseline $GLIBC_BASELINE)"

  local bundle="$CARGO_TARGET_DIR/release/bundle"
  local deb=( "$bundle"/deb/*.deb ) appimage=( "$bundle"/appimage/*.AppImage ) rpm=( "$bundle"/rpm/*.rpm )
  test "${#deb[@]}" -eq 1
  test "${#appimage[@]}" -eq 1
  test "${#rpm[@]}" -eq 1
  cp "${deb[0]}" "$dist/jiojiopaw-linux-amd64-$flavor.deb"
  cp "${appimage[0]}" "$dist/jiojiopaw-linux-amd64-$flavor.AppImage"
  cp "${rpm[0]}" "$dist/jiojiopaw-linux-amd64-$flavor.rpm"
}

extract_deb() {
  mkdir -p "$work/$1-deb"
  dpkg-deb -x "$dist/jiojiopaw-linux-amd64-$1.deb" "$work/$1-deb"
}

# `rpm2archive` writes its OWN output file next to the input and prints nothing — it is not a
# filter. Rehearsals #1–#3 piped `rpm2cpio | cpio` and died with zero stderr; #4 redirected
# rpm2archive's stdout and got a 0-byte tar. The file form works on every rpm >= 4.14; the `.t*`
# glob tolerates the suffix depending on `-n`; `test -s` keeps an empty result attributable.
extract_rpm() {
  local copy="$work/$1-src.rpm"
  mkdir -p "$work/$1-rpm"
  cp "$dist/jiojiopaw-linux-amd64-$1.rpm" "$copy"
  rpm2archive -n "$copy"
  local tars=( "$copy".t* )
  test "${#tars[@]}" -eq 1
  test -s "${tars[0]}"
  tar -xf "${tars[0]}" -C "$work/$1-rpm"
}

extract_appimage() {
  local image="$work/$1.AppImage"
  cp "$dist/jiojiopaw-linux-amd64-$1.AppImage" "$image"
  chmod +x "$image"
  mkdir -p "$work/$1-appimage"
  (cd "$work/$1-appimage" && "$image" --appimage-extract >/dev/null)
}

# ── Full ────────────────────────────────────────────────────────────────────────────────
build_flavor full
extract_deb full
node packages/scripts/assert-bundle-contents.js --root "$work/full-deb" --flavor full --platform linux-amd64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets
node packages/scripts/assert-url-schemes.js --platform linux-amd64 --root "$work/full-deb"
extract_rpm full
node packages/scripts/assert-bundle-contents.js --root "$work/full-rpm" --flavor full --platform linux-amd64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets
node packages/scripts/assert-url-schemes.js --platform linux-amd64 --root "$work/full-rpm"
extract_appimage full
node packages/scripts/assert-bundle-contents.js --root "$work/full-appimage/squashfs-root" --flavor full --platform linux-amd64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets

# ── Lite ────────────────────────────────────────────────────────────────────────────────
build_flavor lite
extract_deb lite
node packages/scripts/assert-bundle-contents.js --root "$work/lite-deb" --flavor lite --platform linux-amd64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets
node packages/scripts/assert-url-schemes.js --platform linux-amd64 --root "$work/lite-deb"
extract_rpm lite
node packages/scripts/assert-bundle-contents.js --root "$work/lite-rpm" --flavor lite --platform linux-amd64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets
node packages/scripts/assert-url-schemes.js --platform linux-amd64 --root "$work/lite-rpm"
extract_appimage lite
node packages/scripts/assert-bundle-contents.js --root "$work/lite-appimage/squashfs-root" --flavor lite --platform linux-amd64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets

node packages/scripts/release-artifact-manifest.js --mode build --directory unsigned/linux-amd64 --platform linux-amd64
ls -l "$dist"
