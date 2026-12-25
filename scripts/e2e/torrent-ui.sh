#!/usr/bin/env bash
# Drive the torrent parts of ndm-desktop for real: a local seeder (127.0.0.1 only), a daemon in
# loopback-only mode and the desktop app under a PRIVATE Xvfb (:79), clicked with XTEST
# (scripts/e2e/xtest.py refuses any other display). Run ON the build host, never against a real session:
#   scripts/e2e/torrent-ui.sh up            start seeder, Xvfb, daemon with two torrents, app (details of the first)
#   scripts/e2e/torrent-ui.sh app [args]    (re)start the app with extra args, e.g. --add-torrent FILE
#   scripts/e2e/torrent-ui.sh click X Y     click in the Xvfb
#   scripts/e2e/torrent-ui.sh type TEXT | key NAME
#   scripts/e2e/torrent-ui.sh shot NAME     screenshot to $OUT/NAME.png
#   scripts/e2e/torrent-ui.sh ndm ARGS...   run `ndm` against the test daemon (e.g. files, list, limit)
#   scripts/e2e/torrent-ui.sh down          stop everything it started (by PID) and delete $H
set -u
OLDHOME=${OLDHOME:-$HOME}; export OLDHOME
cd "$(dirname "$0")/../.."
B=${B:-$PWD/target/debug}
H=${H:-/tmp/ndmtfix-ui}
D=:79
OUT=${OUT:-$HOME/ndmtfix-shots}; export OUT
mkdir -p "$OUT"
export DISPLAY=$D RUST_FONTCONFIG_DLOPEN=1 VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json
export NDM_HOME=$H HOME=$H/home NDM_BIN=$B/ndm NDM_TORRENT_NET=local XDG_RUNTIME_DIR=/run/user/$(id -u)
unset DBUS_SESSION_BUS_ADDRESS WAYLAND_DISPLAY
XVFB=$OLDHOME/ndm-s1-debs/root/usr/bin/Xvfb

pidfile() { echo "$H/$1.pid"; }
stop_one() { [ -f "$(pidfile "$1")" ] && { kill "$(cat "$(pidfile "$1")")" 2>/dev/null; sleep 0.5; kill -9 "$(cat "$(pidfile "$1")")" 2>/dev/null; rm -f "$(pidfile "$1")"; }; }

case "${1:-}" in
  up)
    "$0" down >/dev/null 2>&1
    rm -rf "$H"; mkdir -p "$H/home/Downloads" "$H/seed/Open Textbooks/physics"
    S="$H/seed/Open Textbooks"
    head -c 20000000 /dev/urandom > "$S/algebra.pdf"
    head -c 15000000 /dev/urandom > "$S/calculus.pdf"
    head -c 25000000 /dev/urandom > "$S/physics/mechanics.pdf"
    head -c 20000000 /dev/urandom > "$S/physics/optics.pdf"
    head -c 20000000 /dev/urandom > "$S/chemistry.pdf"
    head -c 50000 /dev/urandom > "$S/README.txt"
    nohup "$B/examples/seed" "$S" ${SEED_BPS:-1500000} > "$H/seed.log" 2>&1 & echo $! > "$(pidfile seed)"
    sleep 6
    grep '^magnet' "$H/seed.log" > "$H/magnet.txt"
    grep '^peer' "$H/seed.log" | cut -d' ' -f2 > "$H/peer.txt"
    grep '^torrent' "$H/seed.log" | cut -d' ' -f2 > "$H/tfile.txt"
    nohup "$XVFB" $D -screen 0 1440x900x24 -nolisten tcp -xkbdir /usr/share/X11/xkb > "$OUT/xvfb.log" 2>&1 & echo $! > "$(pidfile xvfb)"
    sleep 1
    # the daemon is started by the first ndm command
    "$B/ndm" get "$(cat "$H/magnet.txt")" --peer "$(cat "$H/peer.txt")" --select 0,1,2,3 -o "$H/home/Downloads" --no-wait
    sleep 8
    "$B/ndm" list
    "$0" app --theme light --select 0
    ;;
  app)
    shift
    stop_one app
    env -u WAYLAND_DISPLAY "$B/ndm-desktop" "$@" > "$OUT/app.log" 2>&1 & echo $! > "$(pidfile app)"
    sleep "${WAIT:-8}"
    ;;
  click) python3 scripts/e2e/xtest.py click "$2" "$3" ;;
  scroll) python3 scripts/e2e/xtest.py scroll "$2" "$3" "$4" ;;
  rclick) python3 scripts/e2e/xtest.py rclick "$2" "$3" ;;
  type) python3 scripts/e2e/xtest.py type "$2" ;;
  key) python3 scripts/e2e/xtest.py key "$2" ;;
  shot) import -window root "$OUT/$2.png"; echo "$OUT/$2.png" ;;
  ndm) shift; "$B/ndm" "$@" ;;
  down)
    stop_one app
    "$B/ndm" daemon stop 2>/dev/null
    stop_one seed
    stop_one xvfb
    rm -rf "$H"
    ;;
  *) sed -n 2,11p "$0"; exit 2 ;;
esac
