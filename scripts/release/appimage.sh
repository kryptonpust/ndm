#!/usr/bin/env bash
# Assemble NDM-<version>-<arch>.AppImage from the dist binaries.
#
#   scripts/release/appimage.sh [--runtime FILE] [--out DIR]
#
# Why not cargo-packager's AppImage format: it downloads AppRun, linuxdeploy and a
# "continuous" linuxdeploy plugin from GitHub without any hash check and runs them.
# Here the only third-party binary is the AppImage type-2 runtime (MIT, AppImage/type2-runtime),
# whose SHA-256 is pinned in packaging/appimage-runtime.sha256; the squashfs is made by the
# distro's `mksquashfs`. The runtime file is NOT fetched by this script: download the pinned
# release yourself (see the README in scripts/release) and pass --runtime or set APPIMAGE_RUNTIME.
#
# The AppImage contains both binaries. `NDM.AppImage` starts the app; `NDM.AppImage --cli ...`
# or a symlink named `ndm` runs the command line.
set -euo pipefail
cd "$(dirname "$0")/../.."
OUT=dist
RUNTIME="${APPIMAGE_RUNTIME:-}"
while [ $# -gt 0 ]; do
  case "$1" in
    --runtime) RUNTIME="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done
[ -n "$RUNTIME" ] || { echo "need --runtime FILE (see scripts/release/README.md)" >&2; exit 2; }
ARCH="$(uname -m)"
BIN=target/dist
VERSION="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Packager.toml | head -1)"
PINNED="$(awk '{print $1}' packaging/appimage-runtime.sha256)"
ACTUAL="$(sha256sum "$RUNTIME" | awk '{print $1}')"
[ "$PINNED" = "$ACTUAL" ] || { echo "runtime hash $ACTUAL does not match packaging/appimage-runtime.sha256" >&2; exit 1; }
[ -x "$BIN/ndm-desktop" ] && [ -x "$BIN/ndm" ] || { echo "build first: scripts/release/build.sh" >&2; exit 1; }

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
APPDIR="$WORK/NDM.AppDir"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/lib" "$APPDIR/usr/share/metainfo" "$OUT"
install -m755 "$BIN/ndm-desktop" "$BIN/ndm" "$APPDIR/usr/bin/"

# Bundle the shared libraries the binaries link against, except the C library and the
# loader (those must come from the host). Libraries NDM loads at run time (fontconfig,
# Wayland, Vulkan/GL) are not bundled either: they belong to the host's graphics stack.
for exe in "$APPDIR"/usr/bin/*; do
  ldd "$exe" | awk '/=> \// {print $3}'
done | sort -u | while read -r lib; do
  case "$(basename "$lib")" in
    libc.so.*|libm.so.*|libdl.so.*|libpthread.so.*|librt.so.*|libgcc_s.so.*|ld-linux*) ;;
    *) install -m755 "$lib" "$APPDIR/usr/lib/" ;;
  esac
done

cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
export PATH="$HERE/usr/bin:$PATH"
export LD_LIBRARY_PATH="$HERE/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
case "$(basename "${ARGV0:-$0}")" in
  ndm) exec "$HERE/usr/bin/ndm" "$@" ;;
esac
if [ "${1:-}" = "--cli" ]; then
  shift
  exec "$HERE/usr/bin/ndm" "$@"
fi
exec "$HERE/usr/bin/ndm-desktop" "$@"
EOF
chmod 755 "$APPDIR/AppRun"
cp crates/ndm-desktop/assets/ndm-desktop.desktop "$APPDIR/ndm-desktop.desktop"
cp packaging/icons/ndm-512.png "$APPDIR/ndm-desktop.png"
cp packaging/icons/ndm-512.png "$APPDIR/.DirIcon"
cp packaging/linux/dev.ndm.NDM.metainfo.xml "$APPDIR/usr/share/metainfo/"
mkdir -p "$APPDIR/usr/share/doc/ndm"
cp packaging/licences.txt "$APPDIR/usr/share/doc/ndm/copyright"
cp packaging/OFL-Geist.txt "$APPDIR/usr/share/doc/ndm/"

SQ="$WORK/NDM.squashfs"
mksquashfs "$APPDIR" "$SQ" -root-owned -noappend -quiet -comp zstd -Xcompression-level 15 -b 256K \
  || mksquashfs "$APPDIR" "$SQ" -root-owned -noappend -quiet -comp gzip
FINAL="$OUT/NDM-$VERSION-$ARCH.AppImage"
cat "$RUNTIME" "$SQ" > "$FINAL"
chmod 755 "$FINAL"
echo "$FINAL ($(du -h "$FINAL" | cut -f1))"
