# Installers and the signed updater

M1 item 8. Checked 2026-12-19. Principle: adopt reputable, permissively licensed tools; write only glue. The trust
decision is ours: **the feed and every artifact it names are signed with Ed25519 and ML-DSA-65, and both must verify**
(architecture §7.4).

## Choices

| Job | Choice | Licence | Why |
|---|---|---|---|
| Installers (`.deb`, NSIS, MSI, DMG) | **cargo-packager 0.11.8** (CrabNebula) | MIT OR Apache-2.0 | One config (`Packager.toml`) for every format; native Rust `.deb` generator that needs no downloads. Installed from crates.io with `--locked` |
| AppImage | **own script** (`scripts/release/appimage.sh`): AppDir + distro `mksquashfs` + the upstream type-2 runtime | MIT (runtime) | cargo-packager's AppImage step downloads AppRun, `linuxdeploy` and a `continuous` linuxdeploy plugin from GitHub with **no hash check** and executes them. That fails the "no unverified binaries" rule. Ours has one third-party binary, tagged release `20251108`, SHA-256 pinned in `packaging/appimage-runtime.sha256` (equals the digest GitHub lists for the asset) |
| Flathub | hand-written manifest + `flatpak-cargo-generator` | MIT | Flathub requires its own build; the manifest is syntax-checked only |
| Feed signing, verification | `ndm-publisher` primitives (`SigningKeys`, `PublicKeys`, canonical JSON); `aws-lc-rs` ML-DSA-65, `ed25519-dalek` | see `publisher-crypto.md` | No new crypto. `ndm-update/src/hybrid.rs` only wires them with its own domain-separation tag `NDM-UPDATE-FEED-V1` |
| Download | `reqwest` 0.13 (workspace) | MIT/Apache-2.0 | Same TLS stack as the engine (rustls + aws-lc) |
| Install | `ndm-install` (std only) | ours | AppImage replace, NSIS/MSI run, DMG swap; about 250 lines |
| Version compare | `semver` | MIT/Apache-2.0 | |

### Why not an updater library

- **cargo-packager-updater 0.2.3** (MIT OR Apache-2.0; source read). Its trust model is a single **minisign** signature
  per artifact, checked inside `download_and_install` with no hook for a second signature, and the feed itself is
  unsigned JSON. Using it would make Ed25519-only minisign the trust root, the opposite of what the architecture asks.
  It also pulls `reqwest` 0.12 and `thiserror` 1 beside our 0.13/2, and `ctor`. We took from it what is useful and
  checked in its source: the NSIS switches `/P /R` (passive, relaunch the app) and `/S /R` (silent), the `msiexec`
  approach, and the `APPIMAGE` environment variable for the file to replace.
- **self_update 1.4.0**: GitHub/S3 release listing and zip/tar extraction; its signature option (zipsign) is Ed25519 only
  and tied to its archive format. Not read in depth: listing and README only.
- **velopack 1.3.x**: an installer and update framework with its own packaging tool and runtime stub; it would replace
  cargo-packager rather than complement it. Not read in depth.

## The feed

`<feed base>/<channel>.json`, one file per channel (`stable`, `beta`), served statically:

```json
{ "body": { "schema": "ndm-update/1", "channel": "stable", "version": "0.2.0",
            "released_at": 1797664923, "expires_at": 1802848923, "min_daemon_api": 1,
            "artifacts": [ { "os": "linux", "arch": "x86_64", "format": "appimage",
                             "url": "https://…/NDM-0.2.0-x86_64.AppImage", "size": 31222264,
                             "sha256": "…", "blake3": "…" } ],
            "notes_url": "https://…" },
  "signatures": [ { "alg": "ed25519", "key_id": "k1-…", "sig": "…" },
                  { "alg": "ml-dsa-65", "key_id": "k1-…", "sig": "…" } ] }
```

Signed bytes: `"NDM-UPDATE-FEED-V1" 0x00 ‖ canonical(body)` (RFC 8785 subset, integers only, duplicate keys rejected: the same
canonicaliser as publisher manifests). The tag makes a signature over a manifest or key list useless as a feed.

The **update key** is separate from the publisher root key. The public half is in `ndm_update::UPDATE_KEYS`. With no
key the updater refuses to be built (`UpdateError::NotConfigured`) and no request is ever made; the desktop shows
"Updates aren't set up in this build of NDM." (test: `without_an_update_key_nothing_is_ever_requested`). `DEFAULT_FEED_BASE` is `https://kryptonpust.github.io/ndm/updates`: the feed is
`website/updates/<channel>.json`, published with the website; the files it names are on GitHub Releases, which
redirects a download to another https host.

### What a check enforces (all in `ndm-update`, all tested)

1. size ≤ 256 KiB; strict JSON; both signatures of one trusted key; wrong key, tampering, one signature alone, a signature made for another document type: all refused;
2. schema, `channel` equals the requested channel, `released_at ≤ now + 5 min`, `now < expires_at`;
3. every URL is an absolute `https` URL without credentials (plain `http` to loopback exists only under `cfg(test)`);
   sizes in range; hashes are 64 lower-case hex digits;
4. **monotonic**: a feed whose version is lower than the highest ever accepted (`update.json`: `highest_seen`) is a rollback and is
   refused; a feed not newer than the running app is just "up to date"; nothing ever installs an older version;
5. the artifact is downloaded over https (redirects to plain http refused), streamed to a `.part` file (mode 0600), aborted if it grows
   past the signed size, and finally compared with the signed **size, SHA-256 and BLAKE3**; a mismatch deletes the file. The file is
   verified a second time right before it is installed.

Requests carry only `User-Agent: ndm/<version>` (no cookies, no identifiers, no body). At most one automatic check a day
(24 h + 0–2 h random jitter, 6 h retry after a failure), first one minute after start-up, plus "Check now". Preferences
(`update.json` next to the daemon's token file): `auto_check` (default on), `channel` (default stable), optional `feed_base`
(https), `last_check_at`, `next_check_at`, `highest_seen`. They are not part of the daemon's `Settings` API.

## Installing, per install kind (`ndm_install::InstallKind::detect`)

| Kind | Detected by | Update |
|---|---|---|
| AppImage | `$APPIMAGE` points to a file | download the `appimage` artifact, copy next to the running file, `chmod`, `fsync`, **atomic `rename`** over it; relaunch |
| Windows | `target_os = windows` | run the `nsis` installer with `/P /R` (per-user install, no admin rights); app quits; the installer ends the daemon (`preinstallSection` in `Packager.toml`), since Windows does not replace a running program |
| macOS | exe inside `X.app` | mount the `dmg`, `ditto` the bundle beside the old one, swap, relaunch with `open -n` |
| `.deb` | exe under `/usr` or `/opt` | **not self-updated**: "NDM 0.2.0 is available. Your package manager will install it." |
| Flatpak | `/.flatpak-info` or `$FLATPAK_ID` | not self-updated; "Flathub will install it" |
| portable / dev build | anything else | not self-updated; points to the release notes |

Restart sequence in the desktop app ("Restart to update"): files are replaced when the person clicks "Download and install"
(state *Ready*); on "Restart" the app asks the daemon to stop through the API (`POST /shutdown`, jobs are checkpointed and
re-queued), waits for the socket to go, starts the new binary two seconds later (the app is single-instance, so the new copy must
start after this one has quit) and quits. The new app starts the new daemon. The daemon has to be stopped explicitly: **a daemon
started by an AppImage outlives the app** (tested), so otherwise it would keep running the old code.

### Old and new halves meeting (upgrade test)

The API version must match exactly (`API_VERSION`). `Client::connect_upgrading`: a daemon with an **older** API than the client is told
to exit (`POST /shutdown`, authorised with the token file, no version gate), the client waits for the socket to disappear and
auto-starts the matching daemon; a daemon with a **newer** API is left alone and the client reports the version mismatch (an old app
cannot drive it; updating the app fixes that). The desktop bridge uses it, so an app that was updated while a daemon was running
recovers by itself. Tests: `crates/ndm-cli/tests/upgrade.rs` (fake old daemon + the real new `ndm daemon`; fake newer daemon).

## Release checklist (what only you can do)

1. **Update key**: on an offline machine, `ndm-release keygen --out update-key.json`; paste the printed constant into
   `UPDATE_KEYS` (`crates/ndm-update/src/lib.rs`); store the file offline, with a second copy elsewhere. A lost key means no
   more updates for installed copies (they would have to reinstall); a leaked key means anyone can ship an update, so plan
   rotation: the constant is a list, so a new release can carry both keys.
2. **Feed**: upload the files to a GitHub release first (`--base-url https://github.com/kryptonpust/ndm/releases/download/v<version>`), then commit `dist/stable.json` as `website/updates/stable.json`. Copies already installed ask only this address, so moving it needs a release first.
   Feeds expire after `--valid-days` (default 400, the maximum clients accept): every release re-signs the feed, so this only needs action if a year passes with no release. An expired feed only means no update is offered (the app says "The update information is out of date"); the installed app keeps working.
3. **App id and domain**: `dev.ndm.NDM` (`Packager.toml`, metainfo, Flatpak manifest) is a placeholder; Flathub requires an id that matches a
   domain the project controls. Also the homepage URL in the metainfo.
4. **Authenticode**: a code-signing certificate (EV avoids SmartScreen warnings); configure `[windows]` in `Packager.toml` or `signCommand` in the release environment; build the MSI/NSIS on Windows.
5. **Apple**: Developer ID Application certificate and notarisation credentials (`APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_ID`/`APPLE_PASSWORD`/`APPLE_TEAM_ID` or an API key); build the DMG on a Mac.
6. **Flathub**: submission PR to `flathub/flathub`, a release tag and repository URL in the manifest, `cargo-sources.json` (`scripts/release/flatpak-sources.sh`), a test build with `flatpak-builder`.
7. **AppImage runtime**: vet the pinned runtime once more, or build it yourself, and keep the pin in review.
8. **Licences**: run `scripts/release/notices.py` after any change of dependencies. It writes the GPL and the texts of everything shipped into one file for each app; `build.sh` stops if that is out of date.
9. Run `scripts/release/build.sh`, `test-linux.sh`, `feed.sh`; upload files, then the feed last.

## The other program NDM keeps: `yt-dlp`

`ndm-engine/src/ytdlp.rs`, desktop only. YouTube turns away a `yt-dlp` that is some months old, so NDM keeps its own in
`yt-dlp/` beside its database. Nothing is fetched before somebody adds a YouTube video; after that it looks for a new
version about once a day, in the background, and at once when YouTube refuses the one it has.

- **Trust**: only the project's signing key, built in: RSA 4096, OpenPGP
  `AC0CBBE6848D6A873464AF4E57CF65933B5A7581`. It is the same key on keys.openpgp.org and in the project's repository, and it
  signed the releases from 2023.03.04 to 2026.12.12 that were checked. The key is never fetched, and neither GitHub nor TLS is trusted
  for what a file is.
- **Chain**: signature, then `SHA2-256SUMS`, then the SHA-256 under the build's exact name. Checked again before each use.
- **No way back**: the time in the signature may not be older than that of the copy there is, nor than 2026.12.12.
- **Placing**: a folder of its own (0700) per version, put in place by a rename once the program has started and said its
  version. The last but one stays.
- **Which one is used**: `NDM_YT_DLP`, then NDM's own, then the person's. Until NDM has its own, the person's is used if
  it is less than three months old. With the setting off (`update_yt_dlp`) the person's comes first.
- **If the project changes its key**, updates stop, with "the signature of the new yt-dlp is not right" in the log and the
  copy there is still in use. A new NDM has to bring the new key (`KEY`), after checking it in more than one place.
- **No `ffmpeg`**: `yt-dlp` only fetches the streams, and `ndm_hls::join_files` puts picture and sound together. So only MP4
  streams are taken (H.264, AV1, and VP9 in pieces). There is nothing else to fetch or to trust.
- **Not proof against**: a stolen key of the project, or somebody who can hide that there is a newer version.

## What is not covered

- The Windows and macOS installers and a whole update (with a throwaway key and a feed on the same computer) are tried on GitHub's computers (`windows-installer.yml`, `mac-app.yml`), unsigned; only the buttons of the app are not pressed there.
- Delta updates, staged rollouts and a "skip this version" button do not exist.
- The Updates section of Settings belongs to the Settings screen: the API is `updates::UpdateCmd` / `UpdateMsg` in `ndm-desktop` and `ndm_view::UpdateState::view`.
