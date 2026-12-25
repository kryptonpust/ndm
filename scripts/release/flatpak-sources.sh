#!/usr/bin/env bash
# Generate packaging/flatpak/cargo-sources.json (the offline crate list Flathub builds from).
# Uses flatpak-cargo-generator.py from https://github.com/flatpak/flatpak-builder-tools (MIT);
# fetch it from a release you have vetted and pass its path. Run after every Cargo.lock change.
set -euo pipefail
cd "$(dirname "$0")/../.."
GEN="${1:?usage: flatpak-sources.sh /path/to/flatpak-cargo-generator.py}"
python3 "$GEN" Cargo.lock -o packaging/flatpak/cargo-sources.json
echo "wrote packaging/flatpak/cargo-sources.json"
