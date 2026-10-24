#!/usr/bin/env bash
# macOS arm64 release build: Full + Lite (DMG + .app tar.gz each).
#
# Called by the CircleCI job `release-build-macos` (tag release and rehearsal alike). Replaces the
# macOS half of the retired .github/workflows/release.yml and folds in what only `macos-bundle` had:
# the release path used to ship Tauri's own DMG — whose .app was never signed by us and
# never checked for leaked dylibs — while macos-bundle signed and checked but ran no content gates.
# Each half had what the other lacked.
#
# darwin-amd64 is not built: CircleCI has had no Intel macOS since 2024-06, and an
# Intel package could not be verified by anyone here.
#
# Order per flavor (C3): tauri build (.app only) → ad-hoc sign, inner executables first → dylib gate
# → tar.gz and DMG made FROM THE SIGNED .app → content gates on both → codesign re-verified on the
# copy inside the mounted DMG (the file we actually publish).
#
# Preconditions: release-assets/ (the one Geo snapshot), job-level JJP_BUNDLE_PLATFORM=darwin-arm64
# and JJP_GEO_SNAPSHOT_DIR=release-assets (V7 S1), Rust 1.92, Node 24, pnpm, `pnpm install` done.
# Output: unsigned/darwin-arm64/ (4 artifacts + build-artifacts.json).
#
# check:release-workflow audits this file; keep each content gate on ONE literal line.
set -euo pipefail
set -x # attributable failures: the old Linux step once died with zero diagnostics — never again

cd "$(dirname "$0")/.."
repo="$PWD"
test "${JJP_BUNDLE_PLATFORM:-}" = darwin-arm64
test "${JJP_GEO_SNAPSHOT_DIR:-}" = release-assets
test -s release-assets/assets.snapshot.json

dist="$repo/unsigned/darwin-arm64"
work="$repo/target/release-inspect/darwin-arm64"
rm -rf "$dist" "$work"
mkdir -p "$dist" "$work"

build_flavor() {
  local flavor="$1"
  # ABSOLUTE target dir — the relative form resolved against two bases in the 2026-07-30 rehearsal.
  export CARGO_TARGET_DIR="$repo/target/release/darwin-arm64/$flavor"
  node packages/scripts/prepare-bundle.js --flavor "$flavor" --platform darwin-arm64 --snapshot-dir release-assets
  # launchd 服务三件套进 src-tauri/service,经 tauri.macos.conf.json 的 `service/*` 进 .app
  #   (下面的 ad-hoc 签名按「Contents 下所有可执行文件」签,它们自动在内)。
  node scripts/stage-service.mjs release
  # Only the .app: the DMG is made below from the SIGNED .app (Tauri's own DMG would carry the
  # linker-signed copy, which is what a real Mac showed as flags=0x20002 on 2026-08-18).
  pnpm --filter @jiojiopaw/desktop tauri build --bundles app

  local apps=( "$CARGO_TARGET_DIR"/release/bundle/macos/*.app )
  test "${#apps[@]}" -eq 1
  local app="${apps[0]}"

  # ⭐ ad-hoc signature: Apple Silicon SIGKILLs unsigned arm64 executables. Sign every executable
  #    under Contents before the outer bundle; `--deep` is deprecated and does not cover them.
  # ⛔ EXCEPT the pinned core. codesign rewrites the file, and the content gates compare it byte-for-byte
  #    with the lock (07 §14.4) — rehearsal #194 died exactly there (43,229,330 → 43,247,488 bytes).
  #    Upstream's darwin-arm64 core is already ad-hoc signed by the Go linker: verify that signature
  #    instead of replacing it. An unsigned core fails here, before anything ships.
  find "$app/Contents" -type f -perm +111 ! -name jiojiopaw-mihomo -print0 | xargs -0 -I{} codesign --force --options runtime --sign - "{}"
  while IFS= read -r -d '' core; do
    codesign --verify --strict --verbose=2 "$core"
  done < <(find "$app/Contents" -type f -name jiojiopaw-mihomo -print0)
  codesign --force --sign - "$app"
  codesign --verify --deep --strict --verbose=2 "$app"
  echo SIGNED_OK

  # ⛔ dylib gate: the build machine has Homebrew libraries, users do not (2026-08-18: liblzma).
  local leaks
  leaks="$(mktemp)"
  while IFS= read -r -d '' f; do
    file "$f" | grep -q 'Mach-O' || continue
    otool -L "$f" | sed -n '2,$p' | awk '{print $1}' | grep -vE '^(/usr/lib/|/System/Library/|@rpath/|@executable_path/|@loader_path/)' >> "$leaks" || true
  done < <(find "$app" -type f -perm +111 -print0)
  if [ -s "$leaks" ]; then
    echo "⛔ links against non-system libraries:"
    sort -u "$leaks"
    exit 1
  fi
  echo NO_DYLIB_LEAK

  tar -czf "$dist/jiojiopaw-darwin-arm64-$flavor.tar.gz" -C "$(dirname "$app")" "$(basename "$app")"
  local stage
  stage="$(mktemp -d)"
  ditto "$app" "$stage/$(basename "$app")" # ditto keeps the signature seal; cp -R may not
  ln -s /Applications "$stage/Applications"
  hdiutil create -volname PAW -srcfolder "$stage" -ov -format UDZO "$dist/jiojiopaw-darwin-arm64-$flavor.dmg"
}

mount_dmg() {
  local flavor="$1" mount="$work/$1-dmg"
  mkdir -p "$mount"
  hdiutil attach -nobrowse -readonly -mountpoint "$mount" "$dist/jiojiopaw-darwin-arm64-$flavor.dmg" >/dev/null
  local apps=( "$mount"/*.app )
  test "${#apps[@]}" -eq 1
  codesign --verify --deep --strict --verbose=2 "${apps[0]}"
  echo DMG_REBUILT_AND_VERIFIED
}

# ── Full ────────────────────────────────────────────────────────────────────────────────
build_flavor full
mkdir -p "$work/full-app"
tar -xzf "$dist/jiojiopaw-darwin-arm64-full.tar.gz" -C "$work/full-app"
node packages/scripts/assert-bundle-contents.js --root "$work/full-app" --flavor full --platform darwin-arm64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets
node packages/scripts/assert-url-schemes.js --platform darwin-arm64 --root "$work/full-app"
mount_dmg full
node packages/scripts/assert-bundle-contents.js --root "$work/full-dmg" --flavor full --platform darwin-arm64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets
hdiutil detach "$work/full-dmg"

# ── Lite ────────────────────────────────────────────────────────────────────────────────
build_flavor lite
mkdir -p "$work/lite-app"
tar -xzf "$dist/jiojiopaw-darwin-arm64-lite.tar.gz" -C "$work/lite-app"
node packages/scripts/assert-bundle-contents.js --root "$work/lite-app" --flavor lite --platform darwin-arm64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets
node packages/scripts/assert-url-schemes.js --platform darwin-arm64 --root "$work/lite-app"
mount_dmg lite
node packages/scripts/assert-bundle-contents.js --root "$work/lite-dmg" --flavor lite --platform darwin-arm64 --lock packages/scripts/bundled-assets.lock.json --snapshot release-assets
hdiutil detach "$work/lite-dmg"

node packages/scripts/release-artifact-manifest.js --mode build --directory unsigned/darwin-arm64 --platform darwin-arm64
ls -l "$dist"
