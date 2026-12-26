#!/bin/bash
# Uses an installed /Applications/NDM.app the way a person does, and takes pictures.
# Run by .github/workflows/mac-app.yml on a Mac that nobody uses: it closes and quits the app.
# Usage: try-mac.sh FOLDER_FOR_PICTURES [UPDATE_PROGRAM FOLDER DMG]   (crates/ndm-update/examples/whole_update.rs)
set -u
shots=$1; app=/Applications/NDM.app/Contents/MacOS; failed=0
file=NDM-0.0.2-x86_64.AppImage
sum=ec618b68c9085301f91bbcc8f0a7092258c24be28337cc6397348c60d1a37a78

check() { # NAME COMMAND...
  local name=$1; shift
  if "$@"; then echo "ok      $name"; else echo "FAILED  $name"; failed=1; fi
}
shot() { sleep "${2:-2}"; screencapture -x "$shots/$1.png"; }
running() { pgrep -f "$app/ndm-desktop" >/dev/null; }
gone() { for _ in $(seq 20); do running || return 0; sleep .5; done; return 1; }
windows() { osascript -e 'tell application "System Events" to count windows of process "ndm-desktop"'; }
has_windows() { local n; for _ in $(seq 20); do n=$(windows); [ "$n" = "$1" ] && return 0; sleep .5; done; echo "  windows: $n"; return 1; }
key() { osascript -e "tell application \"System Events\" to keystroke \"$1\" using command down"; }

open /Applications/NDM.app; sleep 12
check "it starts" running
check "it has a window" has_windows 1
shot 01-started

"$app/ndm" get --sha256 $sum -o "$shots/../downloaded" \
  "https://github.com/kryptonpust/ndm/releases/download/v0.0.2/$file"
check "a download is right" bash -c "echo '$sum  $shots/../downloaded/$file' | shasum -a 256 -c >/dev/null"
check "it is marked as from the internet" bash -c "xattr -p com.apple.quarantine '$shots/../downloaded/$file' | grep -q ';NDM;'"
shot 02-downloaded
check "no question after a download" has_windows 1

key w
check "Command-W closes the window" has_windows 0
check "it still runs without a window" running
open /Applications/NDM.app
check "opening it again shows the window" has_windows 1
shot 03-reopened

open "magnet:?xt=urn:btih:dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c&dn=Big+Buck+Bunny"
check "macOS gives it magnet links" test $? = 0
shot 04-magnet 6

key q
check "Command-Q quits" gone
open "magnet:?xt=urn:btih:dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c&dn=Big+Buck+Bunny"; sleep 12
check "a link starts it" running
shot 05-started-by-link
key q; gone || pkill -f "$app/ndm-desktop"

for page in settings history; do
  "$app/ndm-desktop" --theme dark --page $page >"$shots/$page.log" 2>&1 &
  shot "06-$page" 8
  check "the page $page opens" has_windows 1
  key q; gone || pkill -f "$app/ndm-desktop"
done

check "the background service answers" "$app/ndm" status
check "the service is set to start at login" "$app/ndm" daemon install
check "and taken out again" "$app/ndm" daemon uninstall
check "the browser helper is set up" "$app/ndm" native-host install --browser chrome
check "its file is there" test -f "$HOME/Library/Application Support/Google/Chrome/NativeMessagingHosts/dev.ndm.native_host.json"
ls "$HOME/Library/Application Support/Google/Chrome/NativeMessagingHosts/"
check "and taken out again" "$app/ndm" native-host uninstall --browser chrome
"$app/ndm" daemon stop

if [ $# -ge 4 ]; then
  # With NDM's updater, from a feed on this computer: swapped while the app is open, then the service and the app end.
  open /Applications/NDM.app; sleep 8
  touch /Applications/NDM.app/Contents/old
  check "an update is found, downloaded, verified and put in place" "$2" "$3" "$4" /Applications/NDM.app
  "$app/ndm" daemon stop; key q
  sleep 12
  check "the new version starts" running
  check "with a window" has_windows 1
  check "it is the new one" test ! -e /Applications/NDM.app/Contents/old
  check "nothing is left over" test -z "$(ls -A /Applications | grep ndm-)"
  check "its seal is whole" codesign --verify --deep --strict /Applications/NDM.app
  check "it answers" "$app/ndm" status
  shot 07-updated
  key q; gone || pkill -f "$app/ndm-desktop"
  "$app/ndm" daemon stop
fi
if pgrep -f "$app/ndm" ; then echo "FAILED  something still runs"; failed=1; fi
exit $failed
