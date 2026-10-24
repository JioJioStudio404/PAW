#!/usr/bin/env bash
# Finalize the publication set, sign it, and VERIFY the signatures.
#
# Usage: scripts/release-sign.sh release|rehearsal
#   release    CircleCI job `release-sign` in the tag workflow. The minisign secret key arrives as
#              MINISIGN_SECRET_KEY_B64 from the restricted context `jjp-release-signing`, which is
#              attached to THIS job only. Signatures are verified against the repo's minisign.pub,
#              so a context holding the wrong key fails here instead of after publication.
#   rehearsal  Same job in the `release-rehearsal` workflow, which attaches NO context at all. A
#              throwaway key pair is generated in the job; everything else runs unchanged.
#
# Input: unsigned/<platform>/ from the build jobs (workspace). Output: release-files/
# (standard: 8 installers + release-manifest.json + latest.json, each with a .minisig; ipopt: 4 + manifest),
# persisted for `release-publish`.
#
# ⭐ The trusted comment carries `version:<x.y.z>` (tab-separated — the Tauri updater reads it
# and refuses an old, validly signed package announced as new), and the release gets the updater
# manifest `latest.json`: built AFTER the installers are signed (it embeds their .minisig files), then signed.
set -euo pipefail

mode="${1:-}"
case "$mode" in release | rehearsal) ;; *) echo "usage: $0 release|rehearsal" >&2; exit 2 ;; esac
cd "$(dirname "$0")/.."

node packages/scripts/release-artifact-manifest.js --mode finalize --input unsigned --output release-files

# Pinned minisign 0.12: sha256 AND byte size (carried over unchanged from the old workflow).
tmp="$(mktemp -d)"
curl --fail --location --proto '=https' --tlsv1.2 --output "$tmp/minisign.tar.gz" https://github.com/jedisct1/minisign/releases/download/0.12/minisign-0.12-linux.tar.gz
printf '%s  %s\n' '9a599b48ba6eb7b1e80f12f36b94ceca7c00b7a5173c95c3efc88d9822957e73' "$tmp/minisign.tar.gz" | sha256sum --check -
test "$(stat --format=%s "$tmp/minisign.tar.gz")" -eq 271043
tar -xzf "$tmp/minisign.tar.gz" -C "$tmp"
minisign="$(find "$tmp" -type f -path '*/x86_64/minisign' -print -quit)"
test -n "$minisign"
chmod +x "$minisign"

keydir="$(mktemp -d)"
trap 'rm -rf "$keydir"' EXIT
umask 077
if [ "$mode" = release ]; then
  test -n "${CIRCLE_TAG:-}" || { echo 'release signing runs only in a tag pipeline' >&2; exit 1; }
  test -n "${MINISIGN_SECRET_KEY_B64:-}" || { echo 'MINISIGN_SECRET_KEY_B64 is unavailable — is the jjp-release-signing context attached?' >&2; exit 1; }
  printf '%s' "$MINISIGN_SECRET_KEY_B64" | base64 -d > "$keydir/secret.key"
  unset MINISIGN_SECRET_KEY_B64
  pub="minisign.pub"
  tag="$CIRCLE_TAG"
  version="${CIRCLE_TAG#v}"
  version="${version%-ipopt}"
  comment="PAW ${CIRCLE_TAG}"$'\t'"version:${version}"
else
  "$minisign" -G -W -p "$keydir/rehearsal.pub" -s "$keydir/secret.key"
  pub="$keydir/rehearsal.pub"
  version="$(node packages/scripts/check-version-sync.js --print)"
  tag="v${version}"
  comment="PAW rehearsal ${CIRCLE_SHA1:-local}"$'\t'"version:${version}"
fi

for payload in release-files/*; do
  "$minisign" -S -s "$keydir/secret.key" -m "$payload" -x "$payload.minisig" -t "$comment"
done
# 在线更新清单(嵌着上面那些 .minisig),生成后同样签名。
node packages/scripts/release-updater-manifest.js --directory release-files --tag "$tag"
"$minisign" -S -s "$keydir/secret.key" -m release-files/latest.json -x release-files/latest.json.minisig -t "$comment"
rm -f "$keydir/secret.key"

# Presence: every payload has exactly one detached signature, no orphans.
node packages/scripts/release-artifact-manifest.js --mode signatures --directory release-files

# ⭐ M10 · cryptographic verification (the old workflow only checked that .minisig files existed).
for payload in release-files/*; do
  case "$payload" in *.minisig) continue ;; esac
  "$minisign" -Vm "$payload" -p "$pub" -q
done
# Negative control: a verifier that accepts a tampered payload proves nothing.
cp release-files/release-manifest.json "$keydir/tampered.json"
cp release-files/release-manifest.json.minisig "$keydir/tampered.json.minisig"
printf ' ' >> "$keydir/tampered.json"
if "$minisign" -Vm "$keydir/tampered.json" -p "$pub" -q; then
  echo '⛔ negative control: a tampered payload verified' >&2
  exit 1
fi
echo SIGNATURES_VERIFIED
ls -l release-files
