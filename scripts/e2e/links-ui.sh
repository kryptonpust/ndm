#!/usr/bin/env bash
# Links, Settings and History under a PRIVATE Xvfb (:77), clicked with XTEST (scripts/e2e/xtest.py
# refuses any other display). Run ON the build host. Nothing of the real session is touched: private
# NDM_HOME, HOME, XDG_* and XDG_RUNTIME_DIR, no session bus, torrent network off, local server only.
#   scripts/e2e/links-ui.sh up              Xvfb, range server, daemon with finished/failed/cancelled jobs
#   scripts/e2e/links-ui.sh app [args]      (re)start the app (first instance), e.g. --page settings
#   scripts/e2e/links-ui.sh second ARGS     a second launch (the handler path): ndm-desktop -- ARGS
#   scripts/e2e/links-ui.sh click X Y | key NAME | type TEXT | shot NAME
#   scripts/e2e/links-ui.sh ndm ARGS...     `ndm` against the test daemon
#   scripts/e2e/links-ui.sh api PATH        GET against the daemon's API (with the bootstrap token)
#   scripts/e2e/links-ui.sh down            stop what `up` started (by PID) and delete $H
set -u
OLDHOME=${OLDHOME:-$HOME}; export OLDHOME
cd "$(dirname "$0")/../.."
B=${B:-$PWD/target/debug}
H=${H:-/tmp/ndmosh}
D=:77
OUT=${OUT:-$OLDHOME/ndmosh-shots}; export OUT
mkdir -p "$OUT"
export DISPLAY=$D RUST_FONTCONFIG_DLOPEN=1 VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json
export NDM_HOME=$H HOME=$H/home NDM_BIN=$B/ndm NDM_TORRENT_NET=off XDG_RUNTIME_DIR=$H/xrun
export XDG_CONFIG_HOME=$H/home/.config XDG_DATA_HOME=$H/home/.local/share
unset DBUS_SESSION_BUS_ADDRESS WAYLAND_DISPLAY XDG_CURRENT_DESKTOP DESKTOP_SESSION
XVFB=$OLDHOME/ndm-s1-debs/root/usr/bin/Xvfb
N=("$B/ndm" --no-cache --torrent-net off)

pidfile() { echo "$H/$1.pid"; }
stop_one() { [ -f "$(pidfile "$1")" ] && { kill "$(cat "$(pidfile "$1")")" 2>/dev/null; sleep 0.5; kill -9 "$(cat "$(pidfile "$1")")" 2>/dev/null; rm -f "$(pidfile "$1")"; }; }
url() { echo "http://127.0.0.1:18091/$1?size=$2"; }

case "${1:-}" in
  up)
    "$0" down >/dev/null 2>&1
    rm -rf "$H"; mkdir -p "$H/home/Downloads" "$H/xrun"; chmod 700 "$H/xrun"
    nohup python3 scripts/e2e/rangeserver.py 18091 20000000 > "$H/range.log" 2>&1 & echo $! > "$(pidfile range)"
    nohup "$XVFB" $D -screen 0 1440x900x24 -nolisten tcp -xkbdir /usr/share/X11/xkb > "$OUT/xvfb.log" 2>&1 & echo $! > "$(pidfile xvfb)"
    sleep 2
    "${N[@]}" list >/dev/null 2>&1
    for f in "debian-13.2.0-amd64-netinst.iso 30000" "blender-4.5-linux-x64.tar.xz 12000" "notes.pdf 4000" "photos-2026.zip 90000"; do
      set -- $f
      "${N[@]}" get "$(url "$1" "$2")" -o "$H/home/Downloads" >/dev/null 2>&1
    done
    "${N[@]}" get --no-wait "http://127.0.0.1:18091/gone.bin?status=404" -o "$H/home/Downloads" >/dev/null 2>&1
    "${N[@]}" get --no-wait "$(url slow-archive.tar 400000000)" -o "$H/home/Downloads" >/dev/null 2>&1
    sleep 2
    ID=$("${N[@]}" list | awk '/slow-archive/ {print $1}' | head -1)
    [ -n "$ID" ] && "${N[@]}" cancel "$ID" >/dev/null 2>&1
    "${N[@]}" list
    ;;
  app)
    shift
    stop_one app
    env -u WAYLAND_DISPLAY NDM_LOG=info "$B/ndm-desktop" "$@" > "$OUT/app.log" 2>&1 & echo $! > "$(pidfile app)"
    sleep "${WAIT:-7}"
    ;;
  second)
    shift
    env -u WAYLAND_DISPLAY NDM_LOG=info "$B/ndm-desktop" -- "$@" > "$OUT/second.log" 2>&1
    echo "second launch exit=$?"
    sleep "${WAIT:-2}"
    ;;
  click) python3 scripts/e2e/xtest.py click "$2" "$3" ;;
  key) python3 scripts/e2e/xtest.py key "$2" ;;
  type) python3 scripts/e2e/xtest.py type "$2" ;;
  shot) import -window root "$OUT/$2.png"; echo "shot $2" ;;
  ndm) shift; "${N[@]}" "$@" ;;
  api) curl -s --unix-socket "$H/run/ndm.sock" -H "Authorization: Bearer $(cat "$H/bootstrap-token")" "http://x$2" ;;
  down)
    stop_one app
    "$B/ndm" --home "$H" daemon stop >/dev/null 2>&1
    stop_one range; stop_one xvfb
    rm -rf "$H"
    ;;
  *) sed -n 2,12p "$0"; exit 2 ;;
esac
