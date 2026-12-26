<p align="center"><img src="design/assets/logo/ndm-app-icon.svg" width="96" alt=""></p>
<h1 align="center">NDM</h1>
<p align="center"><b>Naive Download Manager.</b> One download manager for all your devices, and for your AI agent.</p>
<p align="center"><a href="https://kryptonpust.github.io/ndm/">Website</a> · <a href="https://github.com/kryptonpust/ndm/releases">Download</a> · <a href="#build-it-yourself">Build</a> · <a href="LICENSE">GPL-3.0</a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/devices-dark.png">
  <img src="docs/images/devices-light.png" alt="The Devices page on a laptop: a desktop and a server are online, with their running downloads.">
</picture>

NDM is a free download manager for Windows, Mac, Linux and Android, with a browser extension and a command line. It needs no account and has no server of its own.

## Start it here, download it there

<img src="docs/images/download-on-light.png" width="420" align="right" alt="Adding a download, with a choice of device">

- **Pick a device for each download.** Start it on your home server from your laptop or phone; it runs there, on that device's connection and disk.
- **See and pause** what all your devices are downloading.
- **Copy finished files** from one device to another. An interrupted copy goes on where it stopped.
- **Let all of them help** with one file, each over its own internet connection. Worth it when they are on different lines.

You connect a device once, with a code. They talk directly to each other, encrypted. They must be switched on, and on the same home network or VPN. More: [docs/mesh.md](docs/mesh.md).

```sh
ndm devices pair                                  # shows a code for the other device
ndm get https://example.org/file.iso --device server
ndm list --all-devices
```

## For AI agents

`ndm mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server, so Claude, Cursor, VS Code and others can download with NDM. For Claude Code:

```sh
claude mcp add ndm -- ndm mcp
ndm agent set --folder ~/models --max-size 50G --device server    # optional limits, and a device it may use
```

With the AppImage there is no `ndm` command; use `claude mcp add ndm -- /path/to/NDM-0.0.3-x86_64.AppImage --cli mcp`.

Then ask: *"Get Llama 3.1 8B onto my server."* The download goes on after the conversation ends. An agent sees only downloads it asked for, and cannot delete or replace files through NDM. It may use none of your other devices until you allow it. More: [docs/agents.md](docs/agents.md).

## Downloads that finish

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/desktop-dark.png">
  <img src="docs/images/desktop-light.png" alt="The list of downloads, and a map of the pieces of one that have arrived.">
</picture>

- **Fetches a file in several parts at once**, where the server allows it, and **goes on where it stopped** after a lost connection, a restart or a crash.
- **Takes over from the browser.** The extension for Chrome, Edge and Brave hands large downloads to NDM; the browser keeps any that NDM can't fetch.
- **Downloads torrents** and magnet links, only the files you choose.
- **Finds videos on web pages** and saves the ones sent in pieces (HLS, DASH) as one file. Not protected or encrypted ones.
- **YouTube on the computer.** Paste a video's link into the desktop app or `ndm get` and choose the quality. This uses [yt-dlp](https://github.com/yt-dlp/yt-dlp), which NDM gets from its project the first time and keeps up to date, taking only versions the project has signed (you can turn that off in Settings). There is nothing to install yourself. The Android app and the browser extension don't take YouTube videos.
- **Waits when you want it to:** for a time, for Wi-Fi without a data limit, or for the charger.
- **Checks files** against the checksum or signature their site publishes, if there is one.

<p align="center"><img src="docs/images/phone-downloads.png" width="260" alt="The list of downloads on Android"> &nbsp; <img src="docs/images/phone-details.png" width="260" alt="A download's details on Android, with a map of its pieces"></p>

## Get it

| | |
|---|---|
| **Windows** | [Download the installer](https://github.com/kryptonpust/ndm/releases/download/v0.0.3/ndm-desktop_0.0.3_x64-setup.exe) (64-bit, tested on Windows 11). Not signed yet: if Windows warns you, choose "More info", then "Run anyway" |
| **macOS 12 and later** | [Download the disk image](https://github.com/kryptonpust/ndm/releases/download/v0.0.3/NDM_0.0.3_aarch64.dmg), for Macs with an Apple chip. Not signed yet: open it once, then allow it in System Settings, Privacy & Security, "Open Anyway" |
| **Linux** | AppImage or `.deb` (64-bit PC) from [Releases](https://github.com/kryptonpust/ndm/releases) |
| **Android 10 and later** | [Download the APK](https://github.com/kryptonpust/ndm/releases/download/v0.0.2/ndm-0.0.2-android.apk), or [build it](apps/android/README.md). It doesn't update itself. Not in Google Play yet |
| **Browser extension** | In NDM: Settings, Browser extension. One click for Chrome on Linux; three short steps for Chrome on Windows and Mac, Edge and Brave; not for Firefox yet ([more](apps/browser-ext/README.md)) |

NDM is young (0.0.3): expect rough edges, and please [report them](https://github.com/kryptonpust/ndm/issues), security problems [privately](SECURITY.md).

## What it knows about you

NDM collects nothing. There is no account, no telemetry and no NDM server that sees your downloads.

Built with its default settings, the Android app shows ads: a bar at the bottom and a card on a download's page ([how to leave them out](apps/android/README.md)). They come from Google AdMob and may be personalised, so Google gets the phone's IP address and advertising ID; where the law requires it, the app asks first. It tells Google nothing about your downloads. The other apps have no ads. More: the [privacy policy](website/privacy.html).

## On the command line

```sh
ndm get https://example.org/large-file.iso
ndm get 'magnet:?xt=urn:btih:...'
ndm get hf://ORG/MODEL            # a Hugging Face repository
ndm get gh://OWNER/REPO           # the files of a GitHub release
ndm list
```

With the AppImage, `./NDM-*.AppImage --cli` is the `ndm` command.

## Build it yourself

NDM is written in Rust, with [GPUI](https://www.gpui.rs) for the desktop and Jetpack Compose for Android.

```sh
cargo build --profile dist -p ndm-desktop -p ndm-cli    # target/dist/ndm-desktop, target/dist/ndm
cargo test --workspace
```

- [Android app](apps/android/README.md)
- [Browser extension](apps/browser-ext/README.md)
- [Linux packages](scripts/release/README.md)
- [How it is built](docs/ndm-architecture.md)

## Licence

[GPL-3.0](LICENSE), for all of it. If you give out a changed version, it must stay under the same licence. The Android app may be combined with Google's ad libraries, which are not free software: [the exception](LICENSE-EXCEPTION.md). The parts by others are listed in [packaging/licences.txt](packaging/licences.txt).
