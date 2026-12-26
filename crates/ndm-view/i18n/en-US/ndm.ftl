# NDM desktop and Android strings (en-US). Voice: plain words, sentence case,
# say what happened and what to do. See design/README.md.
# Numbers, sizes, speeds and times are formatted in Rust and passed in as text.

app-name = NDM

## Sidebar and header
filter-all = All downloads
filter-downloading = Downloading
filter-waiting = Waiting
filter-paused = Paused
filter-failed = Failed
filter-done = Done
sidebar-devices = Devices
sidebar-this-computer = This computer
sidebar-this-computer-state = online
header-title = Downloads
speed-peak = Peak { $speed }
header-count = { $count } downloading
header-summary-idle = Nothing is downloading
header-summary-active = { $count } downloading · { $speed } in total
search-label = Search downloads
search-placeholder = Search
action-add = Add download
action-pause-all = Pause all
action-resume-all = Resume all

## Connection
status-connecting = Connecting to the NDM service…
status-offline = Can't reach the NDM service. Retrying…
status-offline-detail = Your downloads keep their place. NDM reconnects by itself.

## Empty states
empty-all = No downloads yet. Add a link to get started.
empty-title = Ready when you are
empty-help = Copy a link and press { $key }: the link is already filled in. Files, magnet links and .torrent files all work.
empty-filter = Nothing here.
empty-search = No downloads match "{ $query }".

## Rows: names and the end of the secondary line
devices-count = { $n ->
    [one] 1 device
   *[other] { $n } devices
}
parts-count = { $n ->
    [one] 1 part
   *[other] { $n } parts
}
tail-resolving = Resolving…
tail-queued = Waiting in line
tail-starting = Starting…
tail-no-data = Waiting for data…
torrent-peers = { $n ->
    [one] 1 peer
   *[other] { $n } peers
}
torrent-no-peers = Looking for peers
torrent-seeding = Seeding
torrent-files-progress = { $total ->
    [one] { $done } of 1 file done
   *[other] { $done } of { $total } files done
}
torrent-files-count = { $n ->
    [one] 1 file
   *[other] { $n } files
}
tail-eta-seconds = { $n } s left
tail-eta-minutes = { $n } min left
tail-eta-hours = { $h } h { $m } min left
tail-eta-days = { $d } d { $h } h left
tail-verifying = Checking the file…
tail-saving = Saving the file…
tail-paused = Paused
tail-cancelled = Cancelled
tail-verified = Verified
tail-verified-at = Verified · { $when }
tail-signed-by = Signed by { $domain }
tail-matches-published = Matches published checksum
tail-publisher-mismatch = Doesn't match what { $domain } published
tail-verified-cache = Verified · already on this computer, done instantly
tail-done = Done
tail-done-at = Done · { $when }
tail-done-cache = Done · already on this computer, done instantly
tail-waiting-disk = Waiting for disk space. Free some space and it continues.
tail-waiting-torrent = Waiting: running in another job
tail-waiting-other = Waiting: { $reason }
tail-waiting-unmetered = Waiting for an unmetered network
tail-waiting-power = Waiting for power
tail-start-today = Starts at { $time }
tail-start-tomorrow = Starts tomorrow at { $time }
tail-start-date = Starts { $date } at { $time }
tail-window-today = Waiting for the download window. It opens at { $time }
tail-window-tomorrow = Waiting for the download window. It opens tomorrow at { $time }
tail-window-date = Waiting for the download window. It opens { $date } at { $time }
time-today = { $time }
time-yesterday = Yesterday { $time }
time-date = { $date }

## Failures: what went wrong, then the fix
fail-needs-input = The link expired. Open the page again to get a new one.
fail-permanent = The file is not at that link any more. Check the link.
fail-certificate = The site could not prove who it is, so nothing was downloaded. Check the link and the date on this device.
fail-transient = The connection kept failing. Try again when you are back online.
fail-protocol = The server answered in a way NDM can't use. Try again, or use your browser.
fail-integrity = The file did not match its checksum, so it was not kept. Try again.
fail-local = Couldn't save the file: { $message }. Check the folder and the free space.

## Row and details actions
action-pause = Pause
action-resume = Resume
action-start-now = Start now
action-cancel = Cancel
action-remove = Remove from list
action-trash = Move to trash
action-play = Play
pause-all-kept = { $n ->
    [one] 1 download keeps running: its server can't continue a paused download, so it would start over.
   *[other] { $n } downloads keep running: their servers can't continue a paused download, so they would start over.
}
confirm-pause-title = Pause and start over?
confirm-pause-body = The server of "{ $name }" can't continue a paused download. The { $size } downloaded so far would be lost.
confirm-pause-yes = Pause anyway
confirm-pause-no = Keep downloading
server-no-parts = This server can't send parts of a file. NDM uses one connection, and a paused download starts over.
server-no-parts-media = This server can't send parts of a file. You can play it once it has finished. NDM uses one connection, and a paused download starts over.
play-early = Play as soon as possible
play-early-help = Downloads from the beginning, so you can watch while the rest arrives. Slightly slower.
action-delete-permanently = Delete file permanently
action-more = More
action-show-in-folder = Show in folder
action-try-again = Try again
action-all-devices = Use all my devices
action-only-this-device = Only this device
action-check-again = Check again
action-trust-new-key = Trust the new key

## Details
details-empty = Select a download to see its parts, sources and checks.
details-parts-heading = Parts
details-pieces-heading = Every piece
details-pieces-label = { $percent } downloaded
details-parts-summary = { $n ->
    [one] 1 part at once
   *[other] { $n } parts at once
}
details-part = Part { $n }
details-part-this = This computer
details-label-state = State
details-label-source = Source
details-label-size = Size
details-label-downloaded = Downloaded
details-label-may-help = Devices
details-helpers-chosen = Only the chosen devices
details-label-fetched-by = Fetched by
details-label-speed = Speed
details-label-time-left = Time left
details-label-saved-to = Saved to
details-label-checked-by = Checked by
details-label-finished = Finished
details-label-link = Link
details-label-peers = Peers
details-source-torrent = BitTorrent
details-label-upload = Upload
details-label-info-hash = Info hash
details-peers-value = { $peers ->
    [one] 1 ({ $seeds } with everything)
   *[other] { $peers } ({ $seeds } with everything)
}
details-limit-down = Download limit
details-limit-up = Upload limit
details-limit-none = no limit
details-limit-bad = That is not a speed. Try 2M, 500K or off.
details-files-heading = Files
details-files-summary = { $total ->
    [one] { $selected } of 1 file selected · { $size }
   *[other] { $selected } of { $total } files selected · { $size }
}
details-label-sha256 = SHA-256
details-label-blake3 = BLAKE3
details-time-left-seconds = { $n ->
    [one] About 1 second
   *[other] About { $n } seconds
}
details-time-left-minutes = { $n ->
    [one] About 1 minute
   *[other] About { $n } minutes
}
details-time-left-hours = About { $h } h { $m } min
details-time-left-days = About { $d } d { $h } h
details-checked-expected = The { $algo } you asked for
details-checked-none = Not compared with a published checksum
details-checked-cache = Already on this computer, checked before
details-checked-site = The manifest { $domain } signed
details-checked-published = The { $algo } published on { $domain }
details-publisher-site-signed = Signed by { $domain }. The file matches what that site signed with its own key.
details-publisher-checksum = Matches the { $algo } published next to it on { $domain }.
details-publisher-mismatch = This file doesn't match what { $domain } published. Don't open it; download it again from { $domain }.
details-publisher-key-changed = { $domain }'s signing key changed without a handover; NDM didn't trust the new key.
details-publisher-failed = Couldn't check this file with { $domain } ({ $reason }). This says nothing about the file; use "Check again" to try once more.
details-hash-copy = Copy

## Confirmations
confirm-remove-title = Remove this download?
confirm-remove-done = "{ $name }" leaves the list. The file stays on your disk.
confirm-remove-unfinished = "{ $name }" leaves the list and the part that was downloaded is deleted.
confirm-remove-yes = Remove from list
confirm-remove-no = Keep
confirm-delete-title = Delete this file permanently?
confirm-delete-done = "{ $name }" will be deleted from your disk. This can't be undone.
confirm-delete-unfinished = The part of "{ $name }" that was downloaded will be deleted and the download will leave the list. This can't be undone.
confirm-delete-yes = Delete permanently
confirm-delete-no = Keep file
confirm-cancel-title = Cancel this download?
confirm-cancel-body = "{ $name }" stops. You can resume it later.
confirm-cancel-yes = Cancel download
confirm-cancel-no = Keep downloading

## Add download
add-title = Add download
add-link = Link
add-link-placeholder = Paste a link
add-saved-as = Will be saved as { $name }
add-folder = Save in
add-folder-choose = Choose folder
add-cancel = Cancel
add-submit = Add
add-adding = Adding…
add-error-empty = Paste a link to download.
add-error-invalid = That doesn't look like a link. Paste an address that starts with https://.
add-error-scheme = NDM downloads http and https links, magnet links and .torrent files. Other kinds of links are not supported yet.
add-error-v2 = This torrent uses BitTorrent v2 only, which NDM can't download yet.
add-error-folder = Choose a folder to save in.
add-error-folder-relative = Choose a full folder path, for example { $example }.
add-error-failed = Couldn't add it: { $reason }
add-error-no-files = Select at least one file.
add-magnet-hint = A magnet link. Show the files if you want to choose which ones to download.
add-torrent-choose = Choose .torrent file
add-torrent-clear = Remove
add-torrent-show-files = Show files
add-torrent-loading = Reading the file list…
add-torrent-loading-magnet = Looking for peers to read the file list. This can take a minute.
add-torrent-failed = Couldn't read the file list: { $reason }
add-torrent-files = Files
pick-title = Choose files
pick-search = Search, for example: s01 .mkv
pick-all = Select all
pick-none = Select none
pick-all-shown = Select these
pick-none-shown = Unselect these
pick-nothing = No file has all of these words.
pick-hint = Shift-click selects a range. The arrow downloads a file before the others.
pick-first = Download first
pick-first-count = { $n } first
pick-there = Downloaded
pick-folder-summary = { $n ->
    [one] 1 file · { $size }
   *[other] { $n } files · { $size }
}
pick-save = Save
pick-download = Download
pick-open = Choose files…
pick-open-more = Get more files…
pick-more-files = { $n ->
    [one] and 1 more
   *[other] and { $n } more
}
add-torrent-summary = { $total ->
    [one] { $selected } of 1 file · { $size }
   *[other] { $selected } of { $total } files · { $size }
}

## Errors from the service, in words
error-service = The NDM service said no: { $reason }
error-unreachable = Can't reach the NDM service. Retrying…
error-version = NDM and its service are different versions. Restart NDM, or run ndm daemon stop and open NDM again.

## The menu bar of macOS
menu-file = File
menu-add = Add download…
menu-close = Close window
menu-window = Window

## Tray and notifications
tray-show = Show NDM
tray-hide = Hide NDM
tray-pause-all = Pause all
tray-resume-all = Resume all
tray-quit-app = Quit NDM
tray-quit-all = Quit NDM and stop downloads
notify-done-title = Download finished
notify-failed-title = Download failed
notify-body-done = { $name } is saved in { $folder }.
notify-body-failed = { $name }: { $reason }
settings-start-at-login = Start NDM when I sign in

## More add-dialog text
add-free-space = { $size } free

## Add dialog: when a download starts
add-when = When
add-when-now = Now
add-when-at = At a time
add-when-window = In the download window
add-when-time-placeholder = 01:00
add-only-unmetered = Only on unmetered network
add-only-power = Only when plugged in
add-error-time = Enter the time as hours and minutes, for example 01:30.

## Automation page
sidebar-automation = Automation
automation-title = Automation
automation-window-title = Download window
automation-window-help = Downloads added with "In the download window" run only while a window is open. A speed limit applies to every download while its window is open.
automation-window-none = No download window yet.
automation-window-line = { $days }, { $from } to { $to }
automation-window-allday = { $days }, all day
automation-window-cap = Limited to { $speed }
automation-window-open = The window is open. It closes { $when }.
automation-window-closed = The window is closed. It opens { $when }.
automation-window-open-always = The window is open.
automation-window-closed-always = The window is closed.
automation-when-today = at { $time }
automation-when-tomorrow = tomorrow at { $time }
automation-when-date = { $date } at { $time }
automation-cap-now = Downloads are limited to { $speed } while the window is open.
automation-note-metered = This network is metered.
automation-note-battery = This computer is running on battery.
automation-window-days = Days
automation-window-from = From
automation-window-to = To
automation-window-cap-label = Speed limit, MB/s
automation-window-cap-placeholder = No limit
automation-window-add = Add window
automation-window-remove = Remove
automation-days-all = Every day
automation-days-weekdays = Weekdays
automation-days-weekends = Weekends
automation-day-mon = Mon
automation-day-tue = Tue
automation-day-wed = Wed
automation-day-thu = Thu
automation-day-fri = Fri
automation-day-sat = Sat
automation-day-sun = Sun
automation-error-time = Enter the times as hours and minutes, for example 01:00 and 07:00.
automation-error-cap = Enter the speed limit as a number of megabytes per second, or leave it empty.
automation-defaults-title = New downloads
automation-defaults-unmetered = Wait for an unmetered network
automation-defaults-power = Wait until the computer is plugged in
automation-watch-title = Watched folders
automation-watch-help = Link files and .torrent files dropped in a watched folder start downloads. Handled files move to a "done" folder inside it.
automation-watch-none = No watched folders yet.
automation-watch-add = Add folder
automation-watch-remove = Stop watching
automation-watch-dest = Saves to { $folder }
automation-watch-dest-default = Saves to your download folder

## Message bar after a delete
bar-trashed = Moved to trash
bar-undo = Undo
bar-undo-label = Undo: move "{ $name }" back

# ---- Settings (begin) ----
sidebar-settings = Settings
sidebar-history = History
settings-title = Settings
settings-general = General
settings-login = Start NDM when I sign in
settings-login-help = NDM starts hidden in the tray and the download service starts with it.
settings-tray = Show the tray icon
settings-tray-help = Takes effect the next time NDM starts.
settings-hidden = Start hidden
settings-hidden-help = Open in the tray without a window. Needs the tray icon.
settings-ask = Ask before adding links
settings-ask-help = A magnet link, ndm: link or .torrent file opens the add dialog first. Turn this off and they are added at once to your download folder.
settings-downloads = Downloads
settings-folder = Save in
settings-folder-choose = Choose folder
settings-max-jobs = Downloads at the same time
settings-connections = Connections per download
settings-speed = Speed limit, MB/s
settings-speed-help = Leave empty for no limit. A download window can lower it while it is open.
settings-check-site = Check site signatures
settings-check-site-help = After a download, read the site's signed file list, if it has one. NDM remembers the site's key the first time.
settings-check-sums = Check published checksum files
settings-check-sums-help = Look for SHA256SUMS and similar files next to the download.
settings-check-hash = Compute checksums for every download
settings-check-hash-help = Works out the SHA-256 and BLAKE3 of each file, and lets NDM reuse files you already have. Large downloads take longer to finish.
settings-yt-dlp = Get yt-dlp for YouTube and keep it up to date
settings-yt-dlp-help = YouTube videos need it. NDM gets it from the yt-dlp project on GitHub when you first add one, then looks for a new version about once a day. It uses only versions the project has signed.
settings-torrents = Torrents
settings-seed-help = By default a torrent leaves the swarm when it finishes. Seeding shares your connection with strangers, so it stays off until you choose it.
settings-seed-off = Stop when finished
settings-seed-ratio = Share until a ratio of
settings-seed-time = Share for a while
settings-seed-ratio-value = Ratio
settings-seed-time-value = Minutes
settings-upload = Upload limit, MB/s
settings-port-note = NDM picks a port by itself and does not ask your router to open one. Torrents still connect out; fewer peers can reach you.
settings-automation = Automation
settings-automation-text = Schedules, download windows, conditions and watched folders have their own page.
settings-automation-open = Open Automation
settings-browser = Browser extension
settings-browser-help = The extension hands your browser's downloads to NDM. If you loaded it by hand, remove it on the browser's own extensions page too when you no longer want it.
settings-browser-loading = Looking for browsers…
settings-browser-connected = Connected
settings-browser-not-added = Not added
settings-browser-not-found = Not added (this browser was not found)
settings-browser-password = Not added. Your computer asks for your password, because this adds it for everyone who uses Chrome here.
settings-browser-restart = Added. Now close { $browser } completely and open it again. Still not there? Press Remove, then add it again.
settings-browser-by-hand = Three steps left, only this once. This changes to “Connected” by itself.
settings-browser-helper = { $browser } can't keep the extension yet: Mozilla has to sign it first.
settings-browser-add = Add to { $browser }
settings-browser-remove = Remove
settings-browser-update = Update
settings-browser-step-page = 1. Copy the address below, paste it into { $browser }'s address bar and press Enter.
settings-browser-step-developer = 2. On that page, turn on “Developer mode”.
settings-browser-step-load-linux = 3. Click “Load unpacked”. In the window that opens, click Home, then the folder “NDM browser extension”, and confirm with Open or Select.
settings-browser-step-load-mac = 3. Click “Load unpacked”. In the window that opens, press Shift+Command+G, paste the folder's path, press Return, then click Select.
settings-browser-step-load-windows = 3. Click “Load unpacked”. In the window that opens, paste the folder's path next to “Folder” and click “Select Folder”.
settings-browser-copy-page = Copy the address
settings-browser-copy-folder = Copy the folder's path
settings-browser-show-folder = Show the folder
settings-links = Links
settings-links-help = Make NDM open magnet links, ndm: links and .torrent files. Nothing changes until you press the button.
settings-links-status-ours = NDM opens magnet links, ndm: links and .torrent files.
settings-links-status-other = Magnet links open with { $app } now.
settings-links-status-none = No program is set to open magnet links.
settings-links-status-mac = On macOS the installed app registers itself. Choose NDM in Finder (Get Info, Open with) if another app opens these.
settings-links-button = Make NDM the default for magnet links and .torrent files
settings-updates = Updates
settings-updates-check-now = Check now
settings-about = About
settings-about-version = Naive Download Manager (NDM) { $version }
settings-about-licences = Licences
settings-about-data = Data folder
settings-about-data-open = Open folder
settings-error-max-jobs = Enter a number from 1 to 64.
settings-error-connections = Enter a number from 1 to 32.
settings-error-speed = Enter the speed in megabytes per second, for example 2.5, or leave it empty.
settings-error-speed-min = The smallest limit is { $min }.
settings-error-ratio = Enter a ratio such as 1 or 1.5.
settings-error-minutes = Enter a number of minutes, 1 or more.
settings-saved = Saved
# ---- Settings (end) ----

# ---- History (begin) ----
history-title = History
history-filter-all = All { $count }
history-filter-done = Done { $count }
history-filter-failed = Failed { $count }
history-filter-cancelled = Cancelled { $count }
history-today = Today
history-yesterday = Yesterday
history-empty = Nothing has finished yet. Finished, failed and cancelled downloads show up here.
history-empty-filter = Nothing matches.
history-search = Search history
history-outcome-done = Done
history-outcome-failed = Failed. { $reason }
history-outcome-cancelled = Cancelled
history-action-open = Open
history-action-show = Show in folder
history-action-copy = Copy link
history-action-again = Download again
history-action-check = Check again
history-action-remove = Remove from list
history-clear = Clear history
history-clear-title = Clear history?
history-clear-body = This removes { $count } entries from the list. Files you downloaded stay where they are. The unfinished part of a failed or cancelled download is deleted.
history-clear-confirm = Clear history
history-clear-cancel = Keep
history-copied = Link copied
# ---- History (end) ----

history-more = Show more
details-edit-when = Change when it starts
details-edit-when-save = Save
details-edit-when-cancel = Cancel
automation-watch-edit = Edit
automation-watch-save = Save changes
automation-watch-cancel = Cancel
automation-watch-dest-label = Save downloads in (optional)
automation-watch-dest-placeholder = Your download folder
automation-watch-done-label = Move processed files to (optional)
automation-watch-done-placeholder = done

## Devices
sidebar-add-device = Connect a device
devices-title = Devices
devices-intro-title = Use your devices together
devices-intro = Start a download on your computer from the sofa, and copy finished files between your devices. They talk directly to each other, encrypted. No account, no server.
devices-this = This device
devices-other = the other device
devices-online = Online
devices-online-free = Online · { $size } free
devices-offline = Offline
devices-last-seen = Last seen { $when }
devices-role-admin = Admin
devices-role-admin-help = Can also add and remove devices.
devices-role-member = Member
devices-role-member-help = Can start, see and control downloads on your other devices and copy their files.
devices-role-receive = Receive only
devices-role-receive-help = Can do nothing on your other devices. They can start downloads on it.
devices-add = Add a device
devices-join = Join with a code
devices-join-help = On a device that is there already, choose "Add a device". Then paste its code here.
devices-join-placeholder = ndm-pair-1:…
devices-join-go = Join
devices-get-phone-title = Get NDM on your phone
devices-get-phone = For Android 10 and later. Point the phone's camera at the code, or open { $address } on the phone. Then connect the two here.
devices-remove = Remove
devices-remove-title = Remove { $name }?
devices-remove-body = It can no longer reach your other devices, and must be added again to come back. Files on it stay.
devices-leave = Leave
devices-leave-title = Disconnect this device?
devices-leave-body = It forgets your other devices and stops listening for them. Your downloads stay.
devices-removed = Another of your devices removed this one. Disconnect it to start over.
devices-accept = Let my devices start downloads here
devices-accept-help = They are saved in your download folder.
devices-help = Help my other devices with their downloads
devices-help-help = Fetches parts for them over this device's internet connection. Stops below { $low }% battery unless charging, and on metered connections.
devices-help-metered = Not helping now: this connection is metered, so it could cost you money.
devices-help-unknown = Not helping now: this device can't tell whether the connection is metered.
devices-help-battery = Not helping now: battery is at { $percent }%. It helps again when charging or at { $low }%.
devices-downloads = On your other devices
devices-downloads-none = Nothing on your other devices.
devices-copy = Copy to this device
devices-copying = Copying { $name }: { $percent }
devices-copied = { $name } is in { $folder }.
devices-copy-failed = Couldn't copy { $name }: { $reason }
add-device = Download on
add-device-this = This device
add-device-all = All my devices
add-device-all-help = Each fetches a part and passes it on. Faster only if your devices use different internet connections.
add-device-sent = Downloading on { $name }. You can follow it under Devices.
pair-offer-title = Add a device
pair-offer-text = On the other device, open NDM, choose Devices and "Join with a code". Scan this or copy the text. Both must be on the same network.
pair-copy = Copy the code
pair-copied = Copied
pair-expires = Works once, for { $time } more
pair-join-title = Joining…
pair-joining = Looking for the other device…
pair-compare-title = Do both show these digits?
pair-compare-text = { $name } wants to join. Look at its screen: if it shows other digits, or none, it is not your device.
pair-approve-there = Compare them with the ones on { $name }, and approve there.
pair-yes = They are the same
pair-no = Not the same
pair-done-title = Connected
pair-done-text = This device and { $name } now work together.
pair-failed-title = That did not work
pair-failed-text = { $reason }. Start again to get a new code.
pair-close = Close

# Videos that a site sends in pieces
video-name = Video
video-looking = Asking which qualities there are…
video-looking-slow = The site is slow to answer. Still asking…
video-looking-slow-youtube = Still asking. The first time takes longer, because NDM gets yt-dlp first (about 40 MB)…
video-quality = Quality
video-length = Length { $length }
video-only-quality = The only one
video-size = up to { $size }
video-encrypted = This video is protected against copying, so NDM does not take it.
video-live = This is a live broadcast. NDM can save it once it has ended.
video-sound = This site sends sound and picture apart in a form NDM can't put together yet.
video-closed = This site does not allow downloading its videos.
video-failed = Couldn't get this video: { $reason }
