# Words that differ on a phone, or that only the Android app needs. Everything else comes
# from ndm-view. These replace a message of the same name.

empty-all = Share a link to NDM from any app, or paste one here. Files, magnet links and .torrent files all work.
empty-all-title = Ready when you are
empty-filter-title = Nothing here
empty-filter = Downloads in this state show up here.
empty-search-title = No match
history-empty-title = No history yet
tail-verified-cache = Verified · already on this phone, done instantly
tail-done-cache = Done · already on this phone, done instantly
tail-waiting-unmetered = Waiting for Wi-Fi without a data limit
tail-waiting-power = Waiting for the charger
details-part-this = This phone
details-publisher-failed = Couldn't check this file with { $domain } ({ $reason }). This says nothing about the file.
details-checked-cache = Already on this phone, checked before
add-only-unmetered = Only on Wi-Fi without a data limit
add-only-power = Only while charging
confirm-remove-done = "{ $name }" leaves the list. The file stays on your phone.
confirm-delete-done = "{ $name }" will be deleted from your phone. This can't be undone.
settings-check-hash-help = Works out the SHA-256 and BLAKE3 of each file. Large downloads take longer to finish and use more battery.
settings-speed-help = Leave empty for no limit.
pick-hint = Hold a file to select a range. The arrow downloads a file before the others.

action-share = Share
nav-back = Back
nav-close = Close
search-clear = Clear search
add-paste = Paste
add-waiting = Loading…
add-torrent-fetch = Getting the torrent to see what's in it…
add-torrent-fetch-slow = The site is slow to answer. Still getting the torrent…
add-torrent-fetch-failed = Couldn't get the torrent from this link. If you add it now, NDM tries to save only the small .torrent file.
add-more = When and how
add-short-unmetered = Wi-Fi
add-short-power = Charging
add-exists = This download is already in your list.
add-folder-reset = Use Downloads
add-time-pick = Choose a time
folder-downloads = Downloads
wait-stopped = Android stopped the transfer. It continues when NDM may run again
wait-offline = no connection. It continues when you are back online
publish-lost = the finished file is missing
trash-failed = Couldn't move it to the trash. You can delete it instead.
delete-failed = Couldn't delete the file.
no-app = No app on this phone can open this file.
no-player = No app on this phone can play this.
stopped-by-user = NDM was stopped in the system's list of active apps, so your downloads are paused.
devices-this = This phone
devices-intro = Start a download on your computer from the sofa, and copy finished files between your devices. They talk directly to each other, encrypted. No account, no server.
devices-accept-help = They are saved in your download folder.
devices-only-open = Your other devices reach this phone only while NDM is open or a transfer runs, and on the same network.
devices-join-help = On a device that is there already, open Devices and choose "Add a device". It shows a code to scan or copy.
devices-get-computer-title = Get NDM on your computer
devices-get-computer = Free, for Linux. Send yourself the link, or open { $address } on the computer. Then connect the two here.
devices-get-share = Send the link
devices-agents-title = Your AI agent can use NDM too
devices-agents = On your computer, Claude, Cursor and other apps that support MCP can start downloads for you. You set the limits.
devices-agents-how = How to set it up
empty-all-computer = Use it with your computer
devices-none-yet = No other device is connected yet.
devices-removed = Another of your devices removed this phone. Disconnect it to start over.
devices-keys-lost = The keys that connect this phone to your other devices can't be opened any more. That happens after a restore or a reset. Disconnect this phone, then connect it again.
devices-leave = Disconnect
devices-leave-title = Disconnect this phone?
devices-remove-no = Keep
devices-rename = Rename
devices-role = What it may do
devices-name = Name
devices-save = Save
devices-more = Rename, role, remove
devices-copy = Copy to this phone
devices-copying-now = Copying
devices-copied-now = On this phone
devices-help-help = Fetches parts for them over this phone's internet connection. Stops below { $low }% battery unless charging, and on mobile data or other metered connections.
devices-help-unknown = Not helping now: this phone can't tell whether the connection is metered.
add-device-this = This phone
add-device-there = It goes into the download folder there.
copy-offline = { $name } does not answer. It continues when both are on the same network
copy-failed = Couldn't copy it from { $device }: { $reason }.
copy-checked = The checksum { $device } gave
pair-done-text = This phone and { $name } now work together.
pair-scan = Scan the code
pair-scan-help = Point the camera at the code on the other device.
pair-paste = Paste the code
pair-type = Or enter it as text
pair-camera-off = NDM may not use the camera. Allow it in the phone's settings, or paste the code.
pair-camera-allow = Open settings
pair-code-label = Pairing code: the other device scans it
pair-code-clear = Clear the code
settings-new-downloads = New downloads
settings-notifications = Notifications
settings-notifications-on = Progress and finished downloads are announced.
settings-notifications-off = Notifications are off: you won't see progress or problems when NDM is closed
settings-files-note = Unfinished downloads are kept in NDM's own storage. A finished file is moved to this folder.
settings-torrent-note = A torrent leaves the swarm when it finishes. NDM does not go on sharing finished files.
settings-source = Free and open source, no account. Ads pay for it.
# The same in a build without ads
settings-source-no-ads = Free and open source, with no account and no ads.
settings-privacy = Privacy policy
settings-privacy-help = What NDM and the sites you use can see
settings-ads = Ads
settings-ads-choices = Change your ad privacy choices
# The mark on the ad: it must be clear that it is one
ad-label = Ad
notify-channel-running = Running downloads
notify-channel-done = Finished and failed downloads
notify-starting = Starting…

# Above the downloads of other devices
list-idle-here = Nothing is downloading on this phone

# Heat
settings-pause-hot = Pause when the phone is hot
settings-pause-hot-help = Downloads wait until it has cooled down. A video playing from a running download stops too.
wait-hot = your phone is too hot. It continues by itself when it has cooled down.
notify-hot-title = Downloads are waiting
notify-hot = Waiting: your phone is too hot. It continues by itself when it has cooled down.

# Available to the person's other devices
devices-available-open = Available: only while NDM is open
devices-available-always = Available: always, on Wi-Fi or Ethernet
# Under that line, which says the rest
devices-transfer = A running transfer keeps it reachable too. Devices must be on the same network.
devices-always = Devices must be on the same network.
notify-channel-available = Available to your devices
notify-available = Available to your devices
notify-available-on = They can reach this phone on this network.
notify-available-waiting = Waiting for Wi-Fi or Ethernet.
notify-available-off = Turn off

# Running in the background, and when nothing is downloading (close.rs; Background.kt)
settings-background = Running in the background
settings-background-allowed = Allowed
settings-background-limited = Your phone may stop downloads
settings-when-idle = When nothing is downloading
settings-idle-decide = Let Android decide
settings-idle-decide-help = NDM stays as it is, and Android may close it later.
settings-idle-close = Close NDM
settings-idle-close-help = Closes the app and its background service once everything is done.
settings-idle-stay = Stay available to my devices
settings-idle-stay-help = They can start downloads here and get help at any time. Shows a permanent notification and uses some battery.
settings-idle-stay-unpaired = Connect a device first.
background-title = Let NDM work in the background?
background-body = Your phone may stop downloads when NDM is in the background. Allow it to run without battery restrictions?
background-open = Open settings
background-later = Not now
background-xiaomi-autostart = 1. Turn on "Autostart" for NDM.
background-xiaomi-battery = 2. Set Battery saver to "No restrictions".
background-autostart = Open Autostart

# Progress over other apps (overlay.rs; work/ProgressOverlay.kt)
overlay-setting = Show progress over other apps
overlay-setting-help = A thin tab at the edge of the screen shows each download's progress while you use another app. Tap it for details.
overlay-setting-lost = Android no longer allows NDM to show over other apps.
overlay-summary = NDM, { $count ->
        [one] 1 download
       *[other] { $count } downloads
    }
overlay-more = and { $count } more
overlay-show = Show downloads
overlay-open = Open NDM
overlay-close = Hide until these downloads end
overlay-left = Move to the left edge
overlay-right = Move to the right edge

# A web page: the files it links to, and the page itself when they cannot be found.
page-looking = Looking for files on this page…
page-pick-hint = Hold a file to select a range.
page-looking-slow = The site is slow to answer. Still looking for files…
page-none = No files found on this page. Some sites only show them after a tap or a login: open the page and tap the download there. Add saves only the page itself.
page-failed = Couldn't read this page: { $reason }
page-open = Open the page here
page-not-here = Not in the list? Open the page
page-pictures = Show pictures too ({ $n })
page-group-torrents = Torrents
page-group-apps = Programs
page-group-discs = Disk images
page-group-archives = Archives
page-group-documents = Documents
page-group-video = Video
page-group-audio = Audio
page-group-models = AI models and data
page-group-images = Pictures
page-group-other = Other files
page-summary = { $selected } of { $total } files selected
page-size-unknown = Size unknown
page-added = { $n ->
    [one] Added 1 download
   *[other] Added { $n } downloads
}
page-added-some = Added { $n }, { $failed } could not be added: { $reason }
page-list = List files on this page
page-reload = Reload
page-insecure = The connection to this site is not protected, so NDM did not open it.
page-load-failed = The page did not load. Check the connection, then try again.
page-blob = This site makes the file inside the page, so NDM can't take it over. Use another browser for this one.
page-private = Private: logins and history are erased when you close this page
page-video-found = Video found
page-video-many = { $n } videos found
page-video-pick = Videos on this page
page-video-stream = Sent in pieces
page-video-main = Main video
# Below the main one
page-video-others = Others, often ads and previews
page-video-rights = Only save videos you have the right to.

# The browser
browser-label = Browser
browser-start = This browser is private. Logins and history are erased when you close the page.
browser-address = Search or type an address
browser-back = Back to Downloads
browser-close = Close page
browser-page-open = Page open
settings-browser = Browser
settings-browser-close = Close a page after
settings-browser-close-help = Counts only while you are not looking at the page. Closing NDM closes it too.
settings-browser-after-5 = 5 minutes
settings-browser-after-15 = 15 minutes
settings-browser-after-60 = 1 hour
settings-browser-never = Never
settings-browser-search = Search with
browser-search-for = Search for it
browser-says = { $site } says
browser-leave-title = Leave this page?
browser-leave-text = Changes you made on { $site } may not be saved.
browser-leave = Leave
browser-stay = Stay
browser-ok = OK
browser-cancel = Cancel
