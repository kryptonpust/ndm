#!/bin/bash
# Follows the steps of Settings > Browser extension in the real Chrome, and gets yt-dlp.
# Run by .github/workflows/browser-extension.yml on a Mac that nobody uses.
# Usage: try-extension-mac.sh NDM FOLDER_FOR_PICTURES
set -u
ndm=$1; shots=$2; mkdir -p "$shots"; failed=0
heard="$HOME/Library/Application Support/Google/Chrome/NativeMessagingHosts/dev.ndm.native_host.json"
check() { # NAME COMMAND...
  local name=$1; shift
  if "$@"; then echo "ok      $name"; else echo "FAILED  $name"; failed=1; fi
}
shot() { sleep "${2:-1}"; limited 30 screencapture -x "$shots/$1.png"; }
field() { "$ndm" native-host status | sed -n '/"browser":"chrome"/s/.*"'"$1"'":"\{0,1\}\([^",}]*\).*/\1/p'; }   # a Mac has no python3 of its own
becomes() { for _ in $(seq "${2:-30}"); do [ "$(field state)" = "$1" ] && return 0; sleep 1; done; echo "  state: $(field state)"; return 1; }
limited() { perl -e 'alarm shift; exec @ARGV' "$@"; }   # SECONDS COMMAND: macOS has no timeout
# Only System Events: a program that speaks to Chrome itself needs somebody to allow it.
events() { limited 20 osascript -e "tell application \"System Events\" to $1"; }
window() { [ "$(events 'count windows of process "Google Chrome"' 2>/dev/null || echo 0)" -gt 0 ]; }
# `open` waits until Chrome has started: for ever, if macOS first asks whether to open it at all.
chrome() { limited 60 open -a "Google Chrome" --args --force-renderer-accessibility --no-first-run --no-default-browser-check about:blank; for _ in $(seq 30); do window && break; sleep 1; done; shot 0-chrome 3; window || { echo "FAILED  Chrome has no window"; exit 1; }; limited 30 open -a "Google Chrome"; events 'tell process "Google Chrome" to set position of window 1 to {0, 30}'; events 'tell process "Google Chrome" to set size of window 1 to {1000, 650}'; sleep 1; }
press() { # NAME X Y : the thing with this name in Chrome's window, or else that place
  limited 60 osascript - "$1" "$2" "$3" <<'A'
on run {wanted, x, y}
  tell application "System Events" to tell process "Google Chrome"
    repeat with e in (entire contents of window 1)
      try
        if (name of e is wanted) or (description of e is wanted) or (title of e is wanted) then
          if role of e is in {"AXButton", "AXCheckBox"} then
            click e
            return "  pressed " & wanted
          end if
        end if
      end try
    end repeat
    click at {x as integer, y as integer}
    return "  pressed " & wanted & " by its place"
  end tell
end run
A
}

"$ndm" native-host add-extension --browser chrome | tee "$shots/add.txt"
check "it is not one click here" test "$(field one_click)" = false
check "the steps are left" test "$(field state)" = steps
folder=$(field folder); echo "  $folder"
check "the folder is there" test -f "$folder/manifest.json"
check "the helper is registered" test -f "$heard"

chrome
printf 'chrome://extensions' | pbcopy
events 'keystroke "l" using command down'; events 'keystroke "v" using command down'; events 'key code 36'; shot 1-page 4
press "Developer mode" 975 143; shot 2-developer 2
press "Load unpacked" 85 199; shot 3-window 4
printf %s "$folder" | pbcopy
events 'keystroke "g" using {shift down, command down}'; shot 4-go-to 2
events 'keystroke "v" using command down'; sleep 1; events 'key code 36'; shot 5-chosen 2
events 'key code 36'   # Select is the window's own button.
check "it says Connected" becomes connected
shot 6-loaded 2

quit() { events 'tell process "Google Chrome" to click menu item "Quit Google Chrome" of menu 1 of menu bar item "Google Chrome" of menu bar 1'; for _ in $(seq 20); do pgrep -x "Google Chrome" >/dev/null || return 0; sleep 1; done; return 1; }
check "Chrome closes" quit
echo old > "$folder/ui.css"; chrome; shot 7-again 3
check "it is still there, and its files are renewed" test "$(wc -c < "$folder/ui.css")" -gt 100
quit
"$ndm" native-host remove-extension --browser chrome
check "it is taken away" test ! -e "$folder" -a ! -e "$heard" -a "$(field state)" = none

# YouTube often refuses the addresses of data centres; yt-dlp has to come and run anyway.
"$ndm" get -o "$shots/../video" "https://www.youtube.com/watch?v=jNQXAC9IVRw" > "$shots/youtube.txt" 2>&1; echo "  get: $?"; tail -5 "$shots/youtube.txt"
yt=$(find "$HOME/Library/Application Support" -path '*yt-dlp*' -type f -perm +111 2>/dev/null | head -1); echo "  $yt"
check "NDM got yt-dlp and it runs" bash -c '"$1" --version' - "$yt"
ls -la "$shots/../video" 2>/dev/null
"$ndm" daemon stop
exit $failed
