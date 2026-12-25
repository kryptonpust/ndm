#!/usr/bin/env bash
# End-to-end check of ndm-desktop under Xvfb (software rendering). Run ON the build host:
#   PROFILE=debug|release OUT=~/ndm-e2e-out scripts/e2e/run.sh [stage...]
# Needs target/$PROFILE/{ndm,ndm-desktop}. Everything lives under a private NDM_HOME and HOME in /tmp.
# Stages: shots (default) | rss (idle + 1,000 jobs)
set -u
cd "$(dirname "$0")/../.."
PROFILE=${PROFILE:-debug}
OUT=${OUT:-$HOME/ndm-e2e-out}
BIN=$PWD/target/$PROFILE
E=$PWD/scripts/e2e
H=/tmp/ndme2e
D=:77
export DISPLAY=$D RUST_FONTCONFIG_DLOPEN=1 VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json
mkdir -p "$OUT"

start_env() {
  pkill -u "$USER" -f "$BIN/ndm-desktop" 2>/dev/null; "$BIN/ndm" --home $H daemon stop 2>/dev/null
  pkill -u "$USER" -f "rangeserver.py" 2>/dev/null
  sleep 1; rm -rf $H; mkdir -p $H/home/Downloads
  export DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$(id -u)/bus
  export NDM_HOME=$H HOME=$H/home NDM_BIN=$BIN/ndm XDG_RUNTIME_DIR=/run/user/$(id -u)
  python3 $E/rangeserver.py 18080 1000000 & echo $! > $H/slow.pid
  python3 $E/rangeserver.py 18081 & echo $! > $H/fast.pid
  if ! pgrep -u "$USER" -f "Xvfb $D" >/dev/null; then
    nohup "$OLDHOME/ndm-s1-debs/root/usr/bin/Xvfb" $D -screen 0 1440x900x24 -nolisten tcp -xkbdir /usr/share/X11/xkb >"$OUT/xvfb.log" 2>&1 &
    sleep 1
  fi
  sleep 1
}
OLDHOME=$HOME
shot() { import -window root "$OUT/$1.png"; echo "shot $1"; }
launch() { # theme extra-args...
  local theme=$1; shift
  env -u WAYLAND_DISPLAY NDM_LOG=info "$BIN/ndm-desktop" --theme "$theme" "$@" >"$OUT/app-$theme.log" 2>&1 &
  APP=$!
}
stop_app() { kill $APP 2>/dev/null; sleep 1; kill -9 $APP 2>/dev/null; }
rss() { awk '/VmRSS/{print $2}' /proc/$1/status; }
cleanup() {
  stop_app 2>/dev/null; "$BIN/ndm" --home $H daemon stop 2>/dev/null
  kill $(cat $H/slow.pid $H/fast.pid 2>/dev/null) 2>/dev/null
  pkill -u "$USER" -f "Xvfb $D" 2>/dev/null
}
trap cleanup EXIT

stage=${1:-shots}
start_env
case $stage in
shots)
  launch light; sleep 8; shot 01-light-empty
  python3 $E/xtest.py click 700 400; python3 $E/xtest.py key ctrl+n; sleep 1.5
  python3 $E/xtest.py type "http://127.0.0.1:18080/ubuntu-26.04-desktop-amd64.iso?size=200000000"; sleep 1
  shot 02-light-add-dialog
  python3 $E/xtest.py key Return; sleep 6
  # more rows: one big slow, a few instant, one that fails
  "$BIN/ndm" get --no-wait "http://127.0.0.1:18080/Llama-3.1-70B-Instruct-Q4_K_M.gguf?size=400000000" -o $H/home/Downloads >/dev/null
  "$BIN/ndm" get --no-wait "http://127.0.0.1:18081/debian-13.2.0-amd64-netinst.iso?size=30000000" -o $H/home/Downloads >/dev/null
  "$BIN/ndm" get --no-wait "http://127.0.0.1:18081/blender-4.5-linux-x64.tar.xz?size=12000000" -o $H/home/Downloads >/dev/null
  "$BIN/ndm" get --no-wait "http://127.0.0.1:18081/studio-recording-final.wav?status=403" -o $H/home/Downloads >/dev/null
  sleep 12
  python3 $E/xtest.py click 700 300; python3 $E/xtest.py key Down; sleep 2
  shot 03-light-main-downloading
  stop_app
  launch dark --filter done --select 0; sleep 8; shot 04-dark-finished-details
  stop_app
  launch dark; sleep 6; python3 $E/xtest.py click 700 400; python3 $E/xtest.py key Down; sleep 2; shot 05-dark-main
  python3 $E/xtest.py key ctrl+n; sleep 1.5; python3 $E/xtest.py type "not a link"; sleep 1; shot 06-dark-add-error
  python3 $E/xtest.py key Escape; sleep 1
  stop_app
  launch light --filter done --select 0; sleep 7; shot 07-light-finished-details
  ;;
keys)
  # keyboard: Down selects, Space pauses, Space resumes, Delete asks, Enter removes
  launch light; sleep 7
  "$BIN/ndm" get --no-wait "http://127.0.0.1:18080/keys-test.bin?size=300000000" -o $H/home/Downloads >/dev/null
  sleep 5; python3 $E/xtest.py click 700 400; python3 $E/xtest.py key Down; sleep 1
  echo "--- before"; "$BIN/ndm" list
  python3 $E/xtest.py key space; sleep 2; echo "--- after Space (expect paused)"; "$BIN/ndm" list
  shot 09-keys-paused
  python3 $E/xtest.py key space; sleep 2; echo "--- after Space (expect running)"; "$BIN/ndm" list
  # Delete = move to trash (message bar with Undo), Shift+Delete = delete permanently (asks first)
  python3 $E/xtest.py key Delete; sleep 1; shot 10-keys-trashed
  echo "--- after Delete (expect empty list)"; "$BIN/ndm" list
  ls "$H/home/.local/share/Trash/files" 2>/dev/null
  ;;
actions)
  # per-download actions: hover, More menu, permanent-delete confirmation, Moved to trash bar
  launch "${THEME:-light}"; sleep 7
  "$BIN/ndm" get --no-wait "http://127.0.0.1:18081/debian-13.2.0-amd64-netinst.iso?size=30000000" -o $H/home/Downloads >/dev/null
  "$BIN/ndm" get --no-wait "http://127.0.0.1:18081/blender-4.5-linux-x64.tar.xz?size=12000000" -o $H/home/Downloads >/dev/null
  "$BIN/ndm" get --no-wait "http://127.0.0.1:18080/Llama-3.1-70B-Instruct-Q4_K_M.gguf?size=400000000" -o $H/home/Downloads >/dev/null
  sleep 10
  shot 20-start
  python3 $E/xtest.py move 600 190; sleep 1; shot 21-hover-running
  python3 $E/xtest.py move 600 268; sleep 1; shot 22-hover-done
  python3 $E/xtest.py click 600 268; sleep 1
  python3 $E/xtest.py click 982 268; sleep 1; shot 23-more-menu
  python3 $E/xtest.py key Escape; sleep 1
  python3 $E/xtest.py rclick 600 344; sleep 1; shot 24-context-menu
  python3 $E/xtest.py key Down; python3 $E/xtest.py key Down; python3 $E/xtest.py key Down; sleep 0.5
  python3 $E/xtest.py key Return; sleep 1; shot 25-delete-confirm
  python3 $E/xtest.py key Return; sleep 1; echo "--- Enter keeps the file"; ls $H/home/Downloads
  python3 $E/xtest.py click 600 268; sleep 0.5
  python3 $E/xtest.py key Delete; sleep 1.5; shot 26-moved-to-trash
  echo "--- trash"; ls "$H/home/.local/share/Trash/files"; "$BIN/ndm" list
  python3 $E/xtest.py click 494 814; sleep 2; shot 27-after-undo
  echo "--- after Undo: file back, job back"; ls $H/home/Downloads; "$BIN/ndm" list
  python3 $E/xtest.py key shift+Delete; sleep 1; shot 28-shift-delete-confirm
  python3 $E/xtest.py click 824 512; sleep 1.5
  echo "--- after confirmed permanent delete"; ls $H/home/Downloads; ls "$H/home/.local/share/Trash/files"; "$BIN/ndm" list
  # the inline pause button of the running row, then Space to resume
  python3 $E/xtest.py move 600 190; sleep 0.5; python3 $E/xtest.py click 950 190; sleep 2
  echo "--- after clicking the row's pause icon (expect paused)"; "$BIN/ndm" list | head -2
  shot 29-paused-by-icon
  python3 $E/xtest.py key space; sleep 2
  echo "--- after Space (expect transferring)"; "$BIN/ndm" list | head -2
  # delete the unfinished download: its part file goes to the trash
  python3 $E/xtest.py click 600 190; python3 $E/xtest.py key Delete; sleep 2
  echo "--- partial file in trash; jobs left:"; ls "$H/home/.local/share/Trash/files"; "$BIN/ndm" list
  ;;
a11y)
  # the accessibility bus is not running on a headless host: start it (and stop it afterwards)
  /usr/libexec/at-spi-bus-launcher --launch-immediately >/dev/null 2>&1 & ATSPI=$!
  sleep 2
  gdbus call --session --dest org.a11y.Bus --object-path /org/a11y/bus --method org.freedesktop.DBus.Properties.Set org.a11y.Status IsEnabled "<true>" >/dev/null
  launch light; sleep 7
  "$BIN/ndm" get --no-wait "http://127.0.0.1:18080/a11y-test.bin?size=300000000" -o $H/home/Downloads >/dev/null
  sleep 6
  python3 $E/a11y-dump.py 2>&1 | head -80
  pkill -u "$USER" -f at-spi-bus-launcher; pkill -u "$USER" -f at-spi2-registryd
  ;;
rss)
  launch light; sleep 15; echo "idle RSS kB: $(rss $APP)  (jobs: 0)"
  ls $H/home/Downloads | wc -l
  seq 1 1000 | xargs -P 8 -I{} "$BIN/ndm" get --no-wait "http://127.0.0.1:18081/f{}.bin?size=2000" -o $H/home/Downloads >/dev/null
  sleep 20
  python3 $E/xtest.py click 700 300; python3 $E/xtest.py key Down; sleep 3
  shot 08-1000-jobs
  echo "RSS kB with ~1000 jobs: $(rss $APP)"
  echo "daemon RSS kB: $(rss $(pgrep -u $USER -f 'ndm.* daemon' | head -1))"
  grep -c . "$OUT/app-light.log"
  ;;
esac
