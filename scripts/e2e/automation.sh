#!/usr/bin/env bash
# Screenshots of the automation UI under Xvfb (software rendering). Run ON the build host:
#   PROFILE=debug OUT=~/ndm-auto-shots scripts/e2e/automation.sh
# Needs target/$PROFILE/{ndm,ndm-desktop}. A private NDM_HOME and HOME under /tmp; the daemon's
# "metered" / "on battery" come from a file (NDM_TEST_CONDITIONS_FILE) so rows really wait.
# Processes are stopped by pid (never `pkill -f`, which can kill the ssh shell that runs this).
set -u
cd "$(dirname "$0")/../.."
PROFILE=${PROFILE:-debug}
OUT=${OUT:-$HOME/ndm-auto-shots-$$}
BIN=$PWD/target/$PROFILE
E=$PWD/scripts/e2e
H=/tmp/ndme2e-auto
D=:78
OLDHOME=$HOME
export DISPLAY=$D RUST_FONTCONFIG_DLOPEN=1 VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json
mkdir -p "$OUT"
PIDS=""
cleanup() {
  [ -n "${APP:-}" ] && kill $APP 2>/dev/null
  "$BIN/ndm" --home $H daemon stop >/dev/null 2>&1
  for p in $PIDS; do kill $p 2>/dev/null; done
}
trap cleanup EXIT

rm -rf $H; mkdir -p $H/home/Downloads $H/home/Drop
export NDM_HOME=$H HOME=$H/home NDM_BIN=$BIN/ndm XDG_RUNTIME_DIR=/run/user/$(id -u)
# No session bus: notifications and the tray must not reach the real desktop.
unset DBUS_SESSION_BUS_ADDRESS WAYLAND_DISPLAY
export NDM_TEST_CONDITIONS_FILE=$H/conditions NDM_TEST_AUTOMATION_TICK_MS=500
printf 'metered=true\non_battery=true\n' > $H/conditions
python3 $E/rangeserver.py 18090 1000000 & PIDS="$PIDS $!"
"$OLDHOME/ndm-s1-debs/root/usr/bin/Xvfb" $D -screen 0 1440x900x24 -nolisten tcp -xkbdir /usr/share/X11/xkb >"$OUT/xvfb.log" 2>&1 &
PIDS="$PIDS $!"
sleep 2
shot() { import -window root "$OUT/$1.png"; echo "shot $1"; }
launch() {
  local theme=$1; shift
  env -u WAYLAND_DISPLAY NDM_LOG=info "$BIN/ndm-desktop" --theme "$theme" "$@" >"$OUT/app-$theme.log" 2>&1 &
  APP=$!
}
stop_app() { kill $APP 2>/dev/null; sleep 1; kill -9 $APP 2>/dev/null; APP=""; }
N=("$BIN/ndm" --no-cache --torrent-net off)
url() { echo "http://127.0.0.1:18090/$1?size=$2"; }

"${N[@]}" schedule add --days weekdays --from 01:00 --to 07:00 --cap 5M
"${N[@]}" schedule add --days sat,sun --from 00:00 --to 00:00
"${N[@]}" schedule defaults --unmetered on
"${N[@]}" watch add $H/home/Drop --dest $H/home/Downloads
"${N[@]}" get --no-wait "$(url debian-13.2.0-amd64-netinst.iso 30000000)" -o $H/home/Downloads --unmetered
"${N[@]}" get --no-wait "$(url blender-4.5-linux-x64.tar.xz 12000000)" -o $H/home/Downloads --on-power
"${N[@]}" get --no-wait "$(url night-backup.tar 50000000)" -o $H/home/Downloads --at 01:00
"${N[@]}" get --no-wait "$(url weekend-dump.sql 8000000)" -o $H/home/Downloads --in-window
"${N[@]}" get --no-wait "$(url plain-file.bin 5000000)" -o $H/home/Downloads --at 23:59
sleep 3
"${N[@]}" list

launch light --filter all; sleep 8; shot 30-light-rows-waiting
stop_app
launch light --automation; sleep 8; shot 31-light-automation
stop_app
launch dark --automation; sleep 8; shot 32-dark-automation
stop_app
launch light --open-add "http://127.0.0.1:18090/some-file.iso?size=1000"; sleep 7; shot 33-light-add-when
python3 $E/xtest.py click 576 583 >/dev/null 2>&1
sleep 1; python3 $E/xtest.py type "02:30" >/dev/null 2>&1; sleep 1; shot 34-light-add-when-at
stop_app
echo "--- jobs"
"${N[@]}" list
