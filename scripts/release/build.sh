#!/usr/bin/env bash
# Build the Linux release artifacts into dist/: both binaries (dist profile), .deb, AppImage,
# SHA256SUMS. Run on the build host from the repository root:
#   export RUST_FONTCONFIG_DLOPEN=1 LIBRARY_PATH=$HOME/ndm-s1-libs   # only where development packages are missing
#   scripts/release/build.sh --runtime /path/to/runtime-x86_64
# Needs: cargo, cargo-packager 0.11.x (`cargo install cargo-packager --locked`), mksquashfs.
set -euo pipefail
cd "$(dirname "$0")/../.."
RUNTIME_ARGS=()
while [ $# -gt 0 ]; do
  case "$1" in
    --runtime) RUNTIME_ARGS=(--runtime "$2"); shift 2 ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done
PACKAGER="${CARGO_PACKAGER:-cargo-packager}"

# The version in Packager.toml must be the workspace version, or the files are mislabelled.
WS="$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version = "\([^"]*\)".*/\1/p}' Cargo.toml | head -1)"
PK="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Packager.toml | head -1)"
[ "$WS" = "$PK" ] || { echo "Packager.toml version $PK != workspace version $WS" >&2; exit 1; }

python3 scripts/release/notices.py --check

rm -rf dist
cargo build --profile dist --locked -p ndm-desktop -p ndm-cli
"$PACKAGER" --formats deb --config Packager.toml
scripts/release/appimage.sh "${RUNTIME_ARGS[@]}"
(cd dist && sha256sum -- *.deb *.AppImage > SHA256SUMS && cat SHA256SUMS)
