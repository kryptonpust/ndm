#!/usr/bin/env bash
# Test the Linux packages in dist/ without root and without touching a real desktop session:
#   - .deb: `dpkg -x` into a throwaway root, both binaries run, desktop file + AppStream validate
#   - AppImage: `--appimage-extract-and-run` (no FUSE needed): app and CLI answer --version,
#     the app starts under a PRIVATE Xvfb (:78), starts its daemon, and the daemon keeps
#     running after the app is stopped (so it must be stopped explicitly on update)
# Needs: dpkg, desktop-file-validate, appstreamcli (optional), Xvfb ($XVFB or on PATH).
set -uo pipefail
cd "$(dirname "$0")/../.."
DIST=dist
fail=0
ok() { echo "ok   $*"; }
bad() { echo "FAIL $*"; fail=1; }

DEB="$(ls "$DIST"/*.deb | head -1)"
ROOT="$(mktemp -d)"
trap 'rm -rf "$ROOT" "$H"' EXIT
dpkg -x "$DEB" "$ROOT"
"$ROOT/usr/bin/ndm" --version >/dev/null && ok "deb: ndm --version" || bad "deb: ndm --version"
"$ROOT/usr/bin/ndm-desktop" --version >/dev/null && ok "deb: ndm-desktop --version" || bad "deb: ndm-desktop --version"
desktop-file-validate "$ROOT/usr/share/applications/ndm-desktop.desktop" && ok "deb: desktop file valid" || bad "deb: desktop file"
if command -v appstreamcli >/dev/null; then
  appstreamcli validate --no-net "$ROOT"/usr/share/metainfo/*.xml >/dev/null && ok "deb: AppStream valid" || bad "deb: AppStream"
fi
for f in usr/share/doc/ndm/copyright usr/share/doc/ndm/OFL-Geist.txt usr/share/icons/hicolor/256x256/apps/ndm-desktop.png; do
  [ -s "$ROOT/$f" ] && ok "deb: has $f" || bad "deb: missing $f"
done
grep -q "GNU GENERAL PUBLIC LICENSE" "$ROOT/usr/share/doc/ndm/copyright" && grep -q "WHAT NDM CONTAINS BY OTHERS" "$ROOT/usr/share/doc/ndm/copyright" \
  && ok "deb: licence and notices" || bad "deb: licence and notices"

IMG="$(ls "$DIST"/*.AppImage | head -1)"
export APPIMAGE_EXTRACT_AND_RUN=1
"$IMG" --version | grep -q ndm-desktop && ok "AppImage: app --version" || bad "AppImage: app --version"
"$IMG" --cli --version | grep -q '^ndm ' && ok "AppImage: --cli --version" || bad "AppImage: --cli --version"

XVFB="${XVFB:-$(command -v Xvfb || echo "$HOME/ndm-s1-debs/root/usr/bin/Xvfb")}"
D=:78
H="$(mktemp -d)"
"$XVFB" $D -screen 0 1280x800x24 -nolisten tcp -xkbdir /usr/share/X11/xkb >"$H/xvfb.log" 2>&1 &
XPID=$!
sleep 1
env -u WAYLAND_DISPLAY DISPLAY=$D NDM_HOME="$H/home" HOME="$H" XDG_RUNTIME_DIR="$H" \
  "$IMG" >"$H/app.log" 2>&1 &
APID=$!
sleep 10
if kill -0 $APID 2>/dev/null; then ok "AppImage: the app is running under Xvfb"; else bad "AppImage: the app exited"; tail -5 "$H/app.log"; fi
# The daemon is the app's child `ndm daemon`; ask it through the CLI inside the same AppImage.
if "$IMG" --cli --home "$H/home" daemon status 2>&1 | grep -q "daemon: running"; then
  ok "AppImage: the app started its daemon"
else
  bad "AppImage: no daemon"
fi
kill $APID 2>/dev/null; sleep 2; kill -9 $APID 2>/dev/null
if "$IMG" --cli --home "$H/home" daemon status 2>&1 | grep -q "daemon: running"; then
  ok "AppImage: the daemon outlives the app (an update must stop it)"
  "$IMG" --cli --home "$H/home" daemon stop >/dev/null 2>&1
else
  echo "note the daemon stopped with the app"
fi
kill $XPID 2>/dev/null
exit $fail
