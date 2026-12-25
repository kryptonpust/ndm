# The `ndm:` link scheme, `magnet:` and `.torrent` handlers

NDM registers itself (per user) for `magnet:` links, `ndm:` links and `.torrent` files. **A link only ever opens the add dialog** (or the window). Nothing a link carries can delete, change settings, or start a download the person has not seen — unless they turned off "Ask before adding links" in Settings, which adds into the default folder. A link to an address of this computer or the local network is not added that way, and nothing is asked of it until the person acts.

## `ndm:` grammar

```
ndm:open                       bring the window up
ndm:add?url=<percent-encoded>  open the add dialog with that link filled in
```

`ndm://add?...` and `ndm://open/` are accepted (browsers insert the slashes). Everything else is refused and does nothing: unknown actions (`delete`, `settings`, `run`, ...), a missing, repeated or extra parameter, `ndm:open` with parameters.

The inner `url` must be `http://`, `https://` (with a host) or `magnet:?...xt=...`; never `ndm:`, `file:`, `ftp:`, `javascript:`. Control characters and spaces are refused; any argument over 8 KiB is refused. The same checks run for command-line arguments, `.desktop` `%U`, macOS open-URL events and what a second launch sends to the running app (`crates/ndm-link`, tested).

## Command line

`ndm-desktop [options] [--] [link-or-file ...]`. Registered handlers run `ndm-desktop -- "<link>"`; after `--` nothing is an option. A `.torrent` path (or `file://` URL) opens the add dialog with the file chosen. A second launch sends its arguments to the running app over a per-user local socket (Unix: `ndm-desktop.sock` in the daemon's 0700 run directory, mode 0600; Windows: a named pipe) and exits; no network port is involved.

## Registration

* **Linux:** `MimeType=x-scheme-handler/magnet;x-scheme-handler/ndm;application/x-bittorrent;` in `ndm-desktop.desktop` (`Exec=ndm-desktop -- %U`). Settings > Links has a button that runs `xdg-mime default` for the three types (and writes a per-user `.desktop` if none is installed). Only on click.
* **Windows:** per-user keys `HKCU\Software\Classes\{magnet,ndm,NDM.Torrent,.torrent}` with command `"<exe>" -- "%1"`. Windows keeps its own "user choice"; the settings button makes NDM available and Windows' Default apps page picks it.
* **macOS:** the bundle's `Info.plist` (owned by packaging) declares the types, fragment below. The app handles GPUI's open-URLs event.

```xml
<key>CFBundleURLTypes</key>
<array>
  <dict>
    <key>CFBundleURLName</key><string>BitTorrent magnet link</string>
    <key>CFBundleTypeRole</key><string>Viewer</string>
    <key>CFBundleURLSchemes</key><array><string>magnet</string></array>
  </dict>
  <dict>
    <key>CFBundleURLName</key><string>NDM link</string>
    <key>CFBundleTypeRole</key><string>Viewer</string>
    <key>CFBundleURLSchemes</key><array><string>ndm</string></array>
  </dict>
</array>
<key>CFBundleDocumentTypes</key>
<array>
  <dict>
    <key>CFBundleTypeName</key><string>BitTorrent file</string>
    <key>CFBundleTypeRole</key><string>Viewer</string>
    <key>LSHandlerRank</key><string>Alternate</string>
    <key>CFBundleTypeExtensions</key><array><string>torrent</string></array>
    <key>LSItemContentTypes</key><array><string>org.bittorrent.torrent</string></array>
  </dict>
</array>
```
