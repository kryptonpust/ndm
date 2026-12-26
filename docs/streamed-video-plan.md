# Videos on web pages: plan

Two parts: finding a video on a page, and downloading one that a
site sends in pieces (HLS).

## What NDM takes, and what it does not

| Video | NDM |
|---|---|
| One file (`.mp4`, `.webm`, ...) | Takes it like any download |
| HLS without encryption, with an end | Takes it (this plan) |
| HLS with separate sound, in MP4 pieces | Takes it: picture and sound go into one file |
| HLS with separate sound, in TS pieces | Says that it cannot yet |
| Encrypted pieces (`EXT-X-KEY` other than `NONE`) | Refuses, whatever the method. NDM never asks for a key |
| Live, without an end | Says that it is live |
| DASH (`.mpd`) with an end, in MP4 pieces or one MP4 file per track | Takes it, like HLS |
| DASH in WebM or TS only, or in several periods | Says that it cannot yet |
| DRM (Widevine, PlayReady, FairPlay) | Never |
| YouTube, and pages that show its player | Not in the Android app or the browser extension. The desktop app and `ndm get` take single videos through `yt-dlp`, which NDM keeps up to date (`docs/updater.md`); it joins picture and sound itself |

There are no rules for single sites: NDM offers only what a page openly asks for while the
person watches it.

## Finding it (Android page view)

- The page view sees the address of each request the page makes. It remembers those that are
  video by name or type, for this page only, and nothing is sent anywhere or kept.
- "Video found" shows when there is one; the person chooses it, and its quality for HLS.
- Off on YouTube's hosts (`youtube.com`, `youtu.be`, `youtube-nocookie.com`,
  `googlevideo.com`, `ytimg.com`), also when its player is embedded elsewhere. The desktop app's
  add dialog and `ndm get` are the exception (`engine/youtube.rs`).

## The page view is private

It is also NDM's browser. A new page starts empty. Put away, it stays with its place and its
logins, until the person closes it, NDM closes, or it was not looked at for the time chosen in
Settings (15 minutes at first). Closing erases cookies, logins, history, cache and site data;
what a crash left behind goes at the next start of the app. An older web view (without
profiles and `deleteBrowsingData`) cannot do all of it at once: files of its own may name the
site, and storage of other sites' frames may stay, until that next start. The recent-apps view
does not show the page. A download that needs a login keeps that login until it is finished, since
it could not go on after a pause otherwise; then it is erased, too.

## Downloading HLS (core)

- A new source kind, `Source::Hls { url, height }`: the address of the manifest (an HLS
  playlist or a DASH manifest, told apart by their content), and the
  largest picture height wanted (none: the best). Everything else is found out when it runs,
  since the addresses of pieces often expire.
- A new crate `ndm-hls`: reads playlists and joins MP4 tracks. No network, no other program
  (no ffmpeg), only our own licences.
- The engine gets the pieces several at a time and writes them in order into one part file,
  so that it can be played from the start and a stop costs at most the pieces under way.
- After a stop: the playlist is asked for again. If it is the same video, it goes on after the
  last whole piece; otherwise it starts anew.
- The result: `.ts` for TS pieces, `.mp4` for MP4 pieces.
- Size: unknown until the end; progress counts pieces, by their length in time.
- Playing while it downloads, from the first piece on: the play link sends the part file
  chunked and follows it to the end; a range gets what is there (`bytes a-b/*`). A pause or
  a failure cuts the answer off.
- Cookies, headers, limits on speed and connections, retries, pause and "waiting for Wi-Fi"
  work as for a web file. A login goes only to the playlist's own origin.
- What comes from the network is not trusted: limits on playlist size, number of pieces,
  size of a piece and nesting; pieces only over http(s); no piece from a private address when
  the playlist is on a public one.

## Site scripts (proposed 2026-12-24)

For finer control the person can add a script for a site: one JavaScript file that finds the
media on that site's pages.

- **File:** a header (`name`, `version`, `sites`: exact hosts, or `*.host`) and one function
  that returns a list of `{ url, title, type, quality, referer }`. NDM treats the list like
  what the video finder found.
- **Where it runs:** inside the page, in NDM's page view, only on the hosts in its header.
  It gets no bridge to the app: no files, no list of downloads, no cookies from NDM. What it
  returns is checked like anything else from the network.
- **What it could still do:** what the page itself can, such as act with the person's login on
  that site. So adding one shows its hosts and says this, in plain words.
- **Adding:** from a file or an https link. The person sees name, hosts and address first. Off
  until allowed. An update is never silent: a changed script, and any new host, is asked about.
- NDM comes without scripts, and has no store or list of them.
- YouTube stays closed to scripts in a build for a store. Copy protection stays out for all.
- Google's rules let an app load scripts, but hold the app responsible for what they make
  possible. Read them again before a release; if in doubt, leave this out of the store build.

## Order

1. Page list and page view (branch `page-files`), with "Video found" for single files.
2. `ndm-hls` and the engine (branch `hls`).
3. The app: quality choice, words for what cannot be taken.
4. Site scripts, if wanted: add, allow, turn off, remove, and a small guide for writing one.
5. Later: separate sound in TS pieces, WebM and several periods in DASH, the same finder in the browser extension.

## Google Play, read on 2026-12-24

Pages read: Device and Network Abuse (answer/16559646), Intellectual Property (9888072), Spam
and webviews (9899034), foreground services (13392821). They show no date. Not read: 13315670,
9898783.

- **Copyright:** apps must not encourage infringement. An example given: streaming apps that let
  people save a copy of protected content without permission. Store texts and pictures count.
- **Other services:** an app must not use a service against that service's terms.
- **Scripts loaded at run time** are allowed as such, JavaScript in a webview included, but must
  not make a policy violation possible. A webview with a JavaScript interface that loads
  untrusted pages is a listed violation: NDM's page view has none, and must never get one.
- **Updates:** only through Google Play. No code (dex, JAR, .so) from elsewhere.
- **Not mentioned:** YouTube by name, HLS, encryption, torrents, `REQUEST_INSTALL_PACKAGES`.

**Decided 2026-12-24: one app, for the store too.** Large apps in the store have a built-in
browser that detects videos and offers them (seen: `video.downloader.videodownloader`, over
100 million downloads, updated 2026-12-17). That shows that Google tolerates it, not that it is
safe. So the video finder and HLS stay in, general and without rules for single sites, YouTube
is blocked, and the store page names no site. Site scripts are built last; whether they are in
the first store release is decided before it is handed in.

## Where it stands (2026-12-24, branch `streamed-video`)

Built: files of a page, the private page view, the video finder, HLS with a choice of quality.
Tried in an Android 14 emulator with public test streams (pieces in TS; picture and sound apart
in MP4). Then, on branch `videos-2`: DASH, and playing a video in pieces while it downloads,
both tried with files made by ffmpeg; videos in pieces in the desktop add dialog, `ndm get`
(`--height`, `--dry-run`), the agent interface and `POST /videos/inspect`; the video finder in
the browser extension (off until turned on). Sites that are closed are refused by the service,
whichever app asks. Not built: site scripts, inserted ads that restart the clock.
