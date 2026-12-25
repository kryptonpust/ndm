# NDM for Android

Kotlin and Jetpack Compose over the same Rust engine as the desktop app. The engine, the
torrents and all presentation logic run in the app's own process; there is no server, no
account and no analytics. Android 10 (API 29) and later.

## Build

Needs the Android SDK (platform 36.1, build-tools 36.1.0, NDK 29.0.14033849), a JDK 17 or
later, the Rust toolchain of `rust-toolchain.toml` with the Android targets, and `cargo-ndk`:

```
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
cargo install cargo-ndk
export ANDROID_HOME=~/Android/Sdk

cd apps/android
./gradlew :app:assembleDebug                       # all three ABIs
./gradlew :app:assembleDebug -Pndm.abis=x86_64     # quicker, for the emulator
./gradlew :app:testDebugUnitTest :app:lintDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

Gradle calls Cargo itself: `cargoNdk` builds `crates/ndm-ffi` for each ABI (always with the
workspace's `dist` profile), `uniffiKotlin` writes the Kotlin bindings from a build for this
machine. Only debug signing is set up; there are no release keys here.

`-Pndm.ads=false` builds NDM without the ads, and without Google's ad and consent libraries.
The default is `true`, as in the Google Play version. The ads are `ui/Ad.kt` in
`app/src/ads`, its empty stand-in the one in `app/src/noads`. `app/src/main/assets/licences.txt`
lists the ad libraries for both. A build with ads shows Google's test ads unless
`NDM_ADMOB_APP`, `NDM_ADMOB_UNIT` (the bar) and `NDM_ADMOB_CARD` (the card) hold real IDs. Each setting can be an environment variable
(`NDM_ADS=false`) or a Gradle property (`-Pndm.ads=false`), and is fixed when the app is built.

Generated, checked in, not to be edited: `ui/theme/Tokens.kt` and `res/values*/colors.xml`
(from `design/tokens/tokens.json`: `cargo run -p gen-theme`), and `res/drawable/ic_*.xml` for
the Lucide icons (`python3 apps/android/tools/icons.py`). `ic_mark` and the launcher icon are
written by `design/assets/logo/gen.py` (`ic_launcher_monochrome` is for themed icons).

## How it fits together

```
Compose screens ── StateFlow ── Ndm.kt ── UniFFI ── crates/ndm-ffi ── ndm-api (job service)
        │                         │                      │               └ ndm-engine, ndm-torrent
        └ actions ────────────────┘                      ├ ndm-view (rows, details, forms, words)
Transfers.kt (jobs, service, WorkManager) ◄── Activity ──┤
PhoneHost.kt (MediaStore, folders, network, battery) ◄───┘
```

- **`crates/ndm-ffi`**: `Core` (open, stop, resume, commands), `AddSheet`, `JobPicker`, and the
  callbacks `Listener` (what changed, at most 4 times a second) and `Host` (what only the phone
  can do). Its words are `ndm-view`'s, with `i18n/android.ftl` on top.
- **Kotlin holds no logic of its own** about downloads: it draws records and carries out
  answers such as "ask this first" or "open that file".
- **Files**: a download is written to the app's private storage. When it is finished it is
  copied to Downloads through MediaStore, or to a folder chosen with the system's picker, and
  only then is the private copy removed. No storage permission. Where a copy went is stored
  before it starts, so a kill in the middle leaves neither a lost nor a second file
  (`publish.rs`).
- **Running in the background** (`work/Transfers.kt`): while anything is active the app holds a
  user-initiated data transfer job (Android 14+) or a `dataSync` foreground service (before).
  Downloads that wait for Wi-Fi, the charger or a time are woken by WorkManager, which is
  also the safety net: a wake-up three minutes ahead that the living process keeps putting off.
  (On the emulator Android 14 restarted a killed job at once; Android 17 did not, and the
  safety net brought it back after about four and a half minutes.) If the system takes the permission away, the
  engine writes its checkpoints and stops, and goes on when it may.
- **Heat** (`work/Heat.kt`, the rule in `work/HeatRule.kt`): Settings has "Pause when the phone
  is hot", off unless turned on (kept in the app's preferences). Android stops the transfer job
  while the thermal status is "severe" or worse, and some phones leave it there after they have
  cooled (HyperOS). Off: NDM never stops a download for heat; while the status is severe, the
  foreground service takes over from the job, best while the app is still on the screen, since
  Android may refuse to start it from the background. On: the status is checked against the live
  headroom. Cool: the service takes over in the same way. Really hot (headroom 1 or more): the
  downloads wait, say so, and go on by themselves below 0.9. No reading: the job stays, and
  nothing is said about heat. A video played from a running download stops with it.
- **The browser** (`ui/Browser.kt`, the page itself in `ui/PageView.kt`): a private page over
  the whole screen, opened from the Downloads screen or from "Open the page" in the add sheet.
  The field takes an address (always loaded over `https`), a magnet link, or words to search
  for with DuckDuckGo or Google (Settings); no other scheme is loaded. The keyboard is asked
  not to learn what is typed. A tapped download, a video or the page's files go to the add
  sheet. "Back to Downloads" keeps the page, with its place and logins, and a bar says so;
  "Close page" erases all of it. It also closes with the app, and after going unlooked at for
  the time chosen in Settings (5 minutes, 15 by default, 1 hour, or never). Meanwhile what it
  plays is paused and it can open nothing. It never shows an ad. Where the phone's web view
  has profiles, pages have storage of their own, apart from the ad library's; where it has
  none, no ad runs while a page is kept. An older web view cannot erase everything on closing:
  its own files may still name a site until NDM next starts, which deletes them all.
- **From a browser** (`MainActivity.take`): NDM is offered for `https` links that come with a file
  type. Firefox sends them so (Settings, Downloads, "Manage downloads with another app", off by
  default). Chrome keeps its downloads: there, share the link. Without a type Android 12+ asks only
  the browser. Only the link arrives, no cookies, so a file behind a login does not work. A link to
  a `.torrent`, also a shared one, is fetched and opened as the torrent.
- **Ended by the person** (the system's list of active apps, forced stop): what ran is paused
  at the next start instead of coming back by itself.
- **Background limits** (`Background.kt`): battery optimisation, background restriction and
  notifications are read each time the app comes back. If NDM is limited and was left with a
  transfer running, it asks once, on return, whether to lift the limits, and once more only
  after the system interrupted a transfer in the background (not for a lost network, heat or
  the person; on Android 10 only a stopped service can be noticed). "Open settings" leads to
  Android's battery list, or to NDM's details page when restricted; the one-tap request is not
  used, because Google Play restricts its permission. Xiaomi, Redmi and POCO get two more
  steps and a button to Autostart, which no app can read. The settings screen has the same
  help under "Running in the background".
- **Progress over other apps** (Settings, off unless turned on; `work/ProgressOverlay.kt`
  decides when, `work/OverlayWindow.kt` and `OverlayViews.kt` draw; the rule and the contents
  are in `overlay.rs`): a slim tab at the right or left edge with one upright line per active
  download, the oldest first, four at most and a dot for the rest. It is mostly see-through,
  solid under a finger (the opacities are named in `OverlayViews.kt`), and solid with
  high-contrast text on Android 16. It takes a tap, which opens a card with names, percent and
  speed, and a drag up or down; a swipe from the edge stays Android's "back". The card opens
  NDM, moves to the other edge, or closes the tab until the current downloads are over, and
  folds back after five seconds or a touch outside, which the app below also gets. It needs
  "Display over other apps" (`SYSTEM_ALERT_WINDOW`), because Android lets an app draw on top
  of another only with it. NDM opens that page only when the switch is turned on (Android 11
  and later show the list of apps there). Without the permission the switch stays off; if it
  is taken away later, the line says so. The tab is up only while NDM is out of sight,
  something is active and the screen is on and unlocked. It is also left out while something
  NDM opened lies on top of it, such as a picker, even if the person leaves from there. Some
  makers' phones may keep the card from opening NDM. NDM only looks on: the tab starts no
  service and holds no lock.
- **When nothing is downloading** (Settings; one choice of three, stored in the app's
  preferences because boot reads it before the database is open; `work/Availability.kt`):
  - *Let Android decide* (default): NDM stays as it is, and Android may close it later.
  - *Close NDM* (`close.rs` decides, `work/CloseWhenDone.kt` acts): once something has ended
    and nothing is active, being copied out, sent to or fetched for another device, with the
    app out of sight for a few seconds, NDM stops the engine and the mesh, stores the
    wake-ups and removes its task. Downloads that are paused, or wait for Wi-Fi, the charger
    or a time, do not keep it open. A copy from a device that is away does not either; it goes
    on when NDM is opened again. The process is left to Android: ending it could cut short a
    worker or a notification button that arrives in it.
  - *Stay available to my devices*: see below. It never closes NDM.

## The person's other devices

The phone is a full member of the group that `crates/ndm-mesh` describes: it starts, pauses
and resumes downloads on the others, copies their finished files, and lets them do the same
here (that part has its own switch).

- **Their downloads on the downloads screen**: under "All downloads" and "Downloading", what
  another device has not finished (running, waiting, paused) is listed under "On your other
  devices", with pause and resume; a tap opens Devices. Finished files stay on the Devices
  screen, where they can be copied. Counts and the speed graph are about this phone only.
  While that screen is in sight and a device is linked, the others are followed; no multicast
  lock is taken for it.
- **Pairing**: either side shows the code, as a QR code and as text. The camera is asked for
  only when "Scan the code" is pressed; CameraX supplies the picture and ZXing reads it, on
  the phone. Typing or pasting works without a camera. The device that shows the code approves.
- **Only while it is open**, unless asked otherwise: nothing listens until the first pairing.
  After that the mesh runs while the app is on the screen (and a few seconds longer) or a
  transfer runs. The Devices screen says so. The multicast lock, which finding others needs, is
  held for the same occasions: Devices, pairing, a transfer between devices (`Reach.kt`).
- **"Stay available to my devices"** (the third choice above): a `specialUse` foreground
  service with a permanent quiet notification ("Turn off" is on it) keeps the mesh and the
  multicast lock up while the phone is on Wi-Fi or Ethernet, and idles on mobile data. It
  starts again after a reboot or an update, or else when the app is next opened. No CPU lock
  while it only listens. A download started from another device while NDM is closed runs under
  this service, with CPU and Wi-Fi locks until it is done, because Android gives it no job
  from the background. It needs a connected device; disconnecting, being removed, the last
  other device going, or "Turn off" bring back the default. Choosing it while Android limits
  NDM in the background opens the help for that. The Devices screen shows which of the two
  holds, and leads to Settings.
- **Keys**: `no_backup/data/mesh-identity.json`, sealed with AES-GCM and a key that stays in the
  Android Keystore (`KeySeal.kt`). If that key is gone (restore, reset), the Devices screen says
  so and offers to disconnect; new keys are never made behind the person's back.
- **Copies** ("Copy to this phone", `copies.rs`) are listed, notified, paused and resumed like
  downloads, and go on where they were after the process was killed.
- **Limits**: a torrent with several files is not copied. What this phone saved in a folder
  picked with the system's picker, or on Android 10, cannot be fetched by the others: NDM has
  no path to it. No relay: both must be on the same network.

## Try it on an emulator

`tools/testserver.py` serves made-up files with a set speed, with or without ranges, their
SHA-256, and a small private torrent with its own tracker and peer. The emulator reaches it as
`10.0.2.2`:

```
python3 apps/android/tools/testserver.py 8899
adb shell am start -a android.intent.action.SEND -t text/plain -n io.github.kryptonpust.ndm/dev.ndm.android.MainActivity \
    --es android.intent.extra.TEXT http://10.0.2.2:8899/r/300/40/file.iso
curl http://127.0.0.1:8899/sum/40/file.iso      # compare with sha256sum on the device
```

With an `ndm daemon` on the same machine (give it its own `HOME`, `NDM_HOME` and download
folder): `ndm devices pair` there, then type its code on the phone; the emulator reaches the
addresses in it. To scan instead, put the QR code on the virtual room's wall
(`adb emu virtualscene-image wall code.png`) and walk the camera there. mDNS does not cross the emulator's network, and the machine
cannot reach the phone by itself: for the other direction the port in the phone's code has to
be forwarded (`adb emu redir add udp:PORT:PORT`) and the code rewritten to `127.0.0.1`.

A debug build uses the foreground service on newer systems too while this file exists:
`adb shell run-as io.github.kryptonpust.ndm touch no_backup/use-foreground-service`.

## Limits

- **Twice the space for a moment**: a finished file is copied before the private one goes.
- **After a finished file has moved** the engine no longer has it: asking for the same link
  again downloads it again, and "Check again" (site signatures, checksum files) is left out.
  The checks themselves run once, before the file moves.
- **Downloads that start without the app being opened** (Wi-Fi, charger, a time) get a normal
  worker: about ten minutes at a time, continued in the next turn. Android decides when.
- **Torrents** leave the swarm when they finish. Seeding would need a second copy of the files.
- **Not here yet**: download windows and watched folders (desktop automation),
  one download shared by all devices, a home screen widget, languages other than English, the
  system's proxy settings.
- Playing needs a video app; NDM hands it the file, or an address on this phone while the file
  is still arriving.
- An APK for the Play Store would need a signing key and a declaration for the data transfer
  job and the foreground services (`dataSync`, `specialUse`).
