#!/usr/bin/env bash
# Sign the update feed for the artifacts in dist/ that NDM installs by itself
# (AppImage; also .exe/.dmg when the Windows/macOS builds were copied into dist/).
#
#   scripts/release/feed.sh --key /path/to/update-key.json --version 0.2.0 \
#       --base-url https://updates.example.org/ndm/0.2.0 --notes-url https://example.org/ndm/0.2.0 \
#       [--channel stable|beta] [--valid-days 400]
#
# The key file is the OFFLINE update key made by `ndm-release keygen`; pass its path, it is
# never copied. Output: dist/<channel>.json (upload next to the files; the feed URL is
# <feed base>/<channel>.json). The feed is verified again with the public key before it is kept.
set -euo pipefail
cd "$(dirname "$0")/../.."
KEY= VERSION= BASE= NOTES= CHANNEL=stable DAYS=400
while [ $# -gt 0 ]; do
  case "$1" in
    --key) KEY="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --base-url) BASE="$2"; shift 2 ;;
    --notes-url) NOTES="$2"; shift 2 ;;
    --channel) CHANNEL="$2"; shift 2 ;;
    --valid-days) DAYS="$2"; shift 2 ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done
for v in KEY VERSION BASE NOTES; do [ -n "${!v}" ] || { echo "--${v,,} is required" >&2; exit 2; }; done
ARCH="$(uname -m)"
OS=linux
ARGS=()
for f in dist/*.AppImage; do [ -e "$f" ] && ARGS+=(--artifact "$OS:$ARCH:appimage:$f"); done
for f in dist/*-setup.exe; do [ -e "$f" ] && ARGS+=(--artifact "windows:x86_64:nsis:$f"); done
for f in dist/*.dmg; do
  [ -e "$f" ] || continue
  case "$f" in
    *_aarch64.dmg) ARGS+=(--artifact "macos:aarch64:dmg:$f") ;;
    *_x64.dmg) ARGS+=(--artifact "macos:x86_64:dmg:$f") ;;
    *) echo "$f: for which Macs? (_aarch64.dmg or _x64.dmg)" >&2; exit 1 ;;
  esac
done
[ ${#ARGS[@]} -gt 0 ] || { echo "no self-installable artifacts in dist/" >&2; exit 1; }

cargo run --profile dist --locked -q -p ndm-release -- feed --key "$KEY" --channel "$CHANNEL" \
  --version "$VERSION" --base-url "$BASE" --notes-url "$NOTES" --valid-days "$DAYS" \
  "${ARGS[@]}" --out "dist/$CHANNEL.json"
cargo run --profile dist --locked -q -p ndm-release -- verify --feed "dist/$CHANNEL.json" \
  --key "$KEY" --channel "$CHANNEL" --dir dist
