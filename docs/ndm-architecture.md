# NDM — Architecture Plan

*Drafted 2026-12-18. This is the plan NDM was started from: parts of it are not built, or were built differently. Where another page in this folder says something else, that page is right.*

Principle: **adopt reputable libraries under licences the GPL allows for everything except the one thing that is the product** — the transfer scheduler that turns sources into verified files.

---

## 1. Requirements that drive the design

| Product decision | Architectural consequence |
|---|---|
| Agents are first-class users (§2, §4.1) | **API-first daemon.** Every UI is a client of the same API; MCP and CLI are thin adapters. |
| Idempotent jobs, receipts, verification (§4.2) | A `RequestKey` (hash of the normalised request) finds the latest job for the same request; durable job store; hashing in the write path. |
| Content-addressed cache (§4.2, §6) | Store blobs by hash; materialise into destinations by reflink, else copy or move-and-index-in-place (§4.5). |
| Users never pay | No licence checks, billing SDKs or accounts in any client, and no list, key or service that NDM has to keep up (§7.1). No NDM servers in the data path. |
| All clients open source (D1) | One GPL-3.0 workspace for every client; nothing is closed. No feature flags for paid tiers. |
| Two UIs: GPUI desktop, Android (D5) | Rust core with only small, permissively licensed C pieces (bundled SQLite, the TLS crypto backend); runs as its own daemon process on desktop (the GPUI app is a client), in-process via UniFFI on Android. No iOS. |
| Play-safe build (§8) | Compile-time features: `media-plugin`, `torrent` can be switched off per build. |

## 2. System overview

```
┌──────────────────────────── clients ─────────────────────────────┐
│ Desktop (GPUI)     Android (Kotlin/Compose)  Browser ext (MV3)    │
│ CLI (clap)         MCP server (rmcp)         3rd-party / scripts  │
│   └── desktop, CLI, MCP use ndm-client;  GPUI + Android use ndm-view │
└──────┬───────────────────┬─────────────────────────┬─────────────┘
       │ local socket/pipe │ UniFFI (in-process)      │ native messaging
       ▼                   ▼                          ▼
┌───────────────────────── ndm-daemon ─────────────────────────────┐
│ API layer: axum REST + SSE events + OpenAPI (utoipa), token auth  │
│ ───────────────────────────────────────────────────────────────── │
│ Job service: idempotency, queue, priorities, schedules, policy    │
│ Transfer scheduler (our code): segments, retries, rate limits     │
│ Source drivers:  http │ hf │ object-store │ github │ torrent │ plugin│
│ Storage: blob cache (CAS) │ job DB (SQLite) │ receipts │ settings │
│ Platform adapters: power/network state, notifications, keychain  │
└──────────────────────────────────────────────────────────────────┘
       │ optional, opt-in
       ▼
 NDM Mesh: user's devices (iroh, §7.3)    Fleet LAN cache: team machines (iroh)
```

Deployment shapes, same code:

| Shape | Where | Process model |
|---|---|---|
| Desktop | Win/macOS/Linux | **Two processes:** `ndm daemon` runs as a per-user service (launchd agent, systemd user unit, Windows per-user startup task); the GPUI app is a client over a local socket and starts the daemon if it isn't running. Quitting the app never stops downloads; "Quit NDM completely" in the tray menu stops both |
| Headless daemon | Servers, CI, homelab | `ndm daemon` under systemd/launchd/Windows service; Docker image |
| CLI one-shot | Anywhere | `ndm get …` talks to the running daemon, starting it if needed (`--no-daemon` runs an embedded engine for one-off scripts) |
| Android | Phone/tablet | Core runs in-process in the app; Android owns the lifecycle (§5.3) |

## 3. Build-vs-adopt table

Licence gate: NDM itself is GPL-3.0 (`LICENSE`). Of others, **only MIT / Apache-2.0 / BSD / ISC / Zlib / MPL-2.0 / Unlicense** inside shipped binaries. MPL-2.0 is file-level copyleft and fine as long as changes to those files are published. No GPL or LGPL code by others, so NDM's authors stay free to grant permissions of their own. The one that exists is for Google's ad and consent libraries in the Android app, which are not free software (`LICENSE-EXCEPTION.md`). `scripts/release/notices.py` collects the texts that go with each app. Platform system libraries that are LGPL (e.g. D-Bus/GTK pieces on Linux) are only dynamically linked, which is allowed. GPL tools such as an ffmpeg build run only as separate programs the user installs. Enforce with `cargo-deny` in CI (§9).

Versions are deliberately omitted — pin current releases at project start and let Renovate/Dependabot keep them fresh.

| Subsystem | Adopt | Licence | What we still write |
|---|---|---|---|
| Async runtime | **tokio** | MIT | — |
| HTTP client | **reqwest** (on **hyper**), HTTP/1.1 + HTTP/2; HTTP/3 later when reqwest's support is stable | MIT/Apache | Range requests per segment, validators (ETag/Last-Modified) |
| TLS | **rustls** with the **aws-lc-rs** crypto provider (hybrid post-quantum X25519MLKEM768) + **rustls-platform-verifier** (OS trust store on every platform incl. Android) | MIT/Apache/ISC | Nothing. Never a trust-all mode, never HTTPS→HTTP fallback. Crypto policy in §7.4 |
| DNS (optional DoH) | **hickory-resolver** | MIT/Apache | — |
| Proxy | reqwest built-in (HTTP, HTTPS, SOCKS5) + system proxy detection | — | Settings UI |
| Cookies | **reqwest_cookie_store / cookie_store** | MIT/Apache | Per-job jar fed by the browser extension |
| Retry/backoff | **backon** | Apache | Error classification (§4.4) |
| Rate limiting | **governor** (GCRA token bucket) | MIT | Global + per-job + per-host buckets |
| Header parsing | **headers**, **mime**; small RFC 6266/5987 `Content-Disposition` parser with a test corpus | MIT | ~150 LOC + tests |
| File I/O | std positional writes (`FileExt::write_at` / `seek_write`), **fs4** for preallocation | MIT/Apache | Write-behind buffer per segment |
| Reflink / clone | **reflink-copy** | MIT/Apache | Fallback chain reflink → copy or move-and-index (never hard links, §4.5) |
| Hashing | **blake3**, **sha2**, **md-5** (only to check legacy published sums) | Apache/CC0, MIT/Apache | Streaming hash in write path |
| Hugging Face source | `ndm-sources`: two public JSON endpoints; hf-hub dropped, as it brings its own downloader and cache | — | Mapping `hf://org/repo@rev/path` to pinned URLs, LFS sha256 check, renewal of expired signed links |
| S3 / GCS / Azure | **object_store** (Apache Arrow project) | Apache | Credential discovery hook-up |
| GitHub releases | `ndm-sources`: one JSON endpoint; octocrab not needed | — | Asset digest check |
| BitTorrent | **librqbit** (pure Rust, Apache-2.0). Fallback: libtorrent-rasterbar (BSD-3, C++) behind the same trait if gaps appear | Apache / BSD | `TorrentDriver` adapter, seeding policy |
| Media extraction | **yt-dlp** (Unlicense), only as an external program and on the desktop, fetched from its project and kept up to date. No `ffmpeg`: `ndm-hls` joins picture and sound | — | Process runner, progress parsing; never bundled in Play build |
| Database | **SQLite** via **rusqlite** (bundled), WAL mode, **rusqlite_migration** | Public domain / MIT | Schema (§4.6) |
| Serialization/config | **serde**, **serde_json**, **toml** | MIT/Apache | — |
| Local API | **axum** + **tower-http**, **utoipa** for OpenAPI | MIT | Endpoints, SSE |
| MCP | **rmcp** (official Rust MCP SDK; stdio + Streamable HTTP) | MIT/Apache **[verify]** | Tool definitions (§6.2) |
| CLI | **clap**, **indicatif** | MIT/Apache | Commands |
| Local IPC | **interprocess** (Unix sockets + Windows named pipes, tokio support) **[K, verify]**; hyper serves HTTP over it | MIT/Apache **[verify]** | `ndm-client`, auto-start, version handshake |
| Service registration | **service-manager** (launchd / systemd user / Windows) **[K, verify]** | MIT/Apache **[verify]** | Install/uninstall the per-user daemon |
| Localisation | **fluent-rs** (Mozilla) **[K]** | Apache/MIT | Strings shared by both UIs via `ndm-view` |
| Desktop UI | **GPUI** + **gpui-component** (virtualised table/list); shell crates in §5.1 (tray-icon/ksni, notify-rust, auto-launch, cargo-packager + updater) | Apache/MIT | Screens, custom widgets |
| Desktop updates | **cargo-packager-updater** (signed updates; second ML-DSA signature checked by our wrapper, §7.4) | Apache/MIT | Update feed hosting (static) |
| Android binding | **UniFFI** (Mozilla) Kotlin bindings | MPL-2.0 | Kotlin facade |
| Android UI/background | **Jetpack Compose**, WorkManager, JobScheduler user-initiated data transfer jobs | Apache | Service glue (§5.3) |
| Browser extension | WebExtensions MV3, **webextension-polyfill**; native messaging host | MPL-2.0 / — | Capture logic |
| Secrets | **keyring** (OS keychain/Keystore) | MIT/Apache | — |
| NDM Mesh / LAN cache | **iroh** (QUIC, hole-punching, relays, mDNS discovery) + an RPC layer over it (**irpc**/quic-rpc from the iroh team **[K, verify]**) | MIT/Apache | Pairing, group log, mesh RPC, swarm protocol for cooperative downloads (§7.3) |
| Verified transfer of complete files (Mesh M2, LAN cache) | **iroh-blobs** (BLAKE3 verified, resumable streaming) **[verify]** | MIT/Apache | Glue to the CAS store (§4.5, §7.3) |
| Signatures | **ed25519-dalek** + **ML-DSA-65** via aws-lc-rs (or libcrux) for hybrid long-lived signatures | BSD / Apache-ISC | Hybrid signature format with algorithm IDs (§7.4) |
| Logging/tracing | **tracing**, **tracing-subscriber**, **tracing-appender** | MIT | — |
| Errors | **thiserror** (libs), **anyhow** (bins) | MIT/Apache | — |
| Crash reports (opt-in) | **sentry** (Rust) + Sentry Android SDK | MIT | Scrubbing of URLs/paths before send |
| Testing | **wiremock**, **proptest**, **insta**, **criterion**, **cargo-fuzz** | MIT/Apache | Range/edge-case server fixtures |

The only substantial code we own: **transfer scheduler, job service, CAS store, source-driver glue, API/MCP surface, and the UIs.**

## 4. Core design

### 4.1 Workspace layout

```
ndm/
├─ crates/                       (GPL-3.0, all client code)
│  ├─ ndm-types        IDs, requests, receipts, errors (serde)
│  ├─ ndm-store        SQLite job DB, CAS blob store, receipts
│  ├─ ndm-engine       scheduler, segments, rate limits, retry policy
│  ├─ ndm-sources      http, hf, object-store, github  (feature-gated)
│  ├─ ndm-torrent      librqbit adapter                (feature "torrent")
│  ├─ ndm-api          axum REST + SSE + OpenAPI
│  ├─ ndm-mcp          rmcp server (a client of the daemon via ndm-client)
│  ├─ ndm-daemon       wiring, config, platform adapters, local socket listener
│  ├─ ndm-client       typed async Rust client: local socket/pipe, REST + SSE, auto-start, reconnect
│  ├─ ndm-view         shared presentation logic for both UIs (§5.5)
│  ├─ ndm-ffi          UniFFI facade for Android: in-process engine service + ndm-view + mesh
│  ├─ ndm-cli          `ndm` binary (also `ndm native-host` for the browser extension)
│  ├─ ndm-mesh         device groups: pairing, remote jobs, file pull, cooperative download (§7.3)
│  ├─ ndm-swarm        cooperative download without a transport: scheduler, messages, driver (§7.3)
│  ├─ ndm-together     cooperative download: engine, mesh and swarm put together (§7.3)
│  ├─ ndm-sync         settings/history sync between the user's devices over the mesh
│  ├─ ndm-automation   schedules, watch folders, feeds, post-actions
│  ├─ ndm-fleet        LAN cache peering, central policy, audit export, metrics
│  └─ ndm-publisher    file checks: site-signed manifests (trust on first use), checksum files, hybrid sign/verify primitives (§7.1)
├─ apps/
│  ├─ desktop/         GPUI app (ndm-desktop crate)
│  ├─ android/         Kotlin/Compose app + UniFFI bindings
│  └─ browser-ext/     MV3 extension + native host manifest
└─ deny.toml, renovate.json, CI
```

Higher-level crates (mesh, sync, automation, fleet) depend on the engine, never the reverse. The engine exposes extension traits (`SourceDriver`, `PostAction`, scheduler hooks) so features and plugins plug in without forking.

### 4.2 Job model

```rust
struct JobRequest {
    source: Source,            // Url | HfFile | ObjectStore | GithubAsset | Magnet | TorrentFile | Plugin
    dest: Destination,         // path or "cache only"
    expect: Option<Digest>,    // sha256/blake3 if the caller knows it
    headers: Headers,          // cookies, referer, auth (secret refs, not values)
    policy: Policy,            // priority, network/power conditions, speed cap, deadline
    client_key: Option<String> // caller-chosen idempotency key
}
RequestKey = blake3(normalised(source, dest, expect, client_key))
```

Idempotency rules (a `RequestKey` maps to the *latest* job, not to one job forever):

| Existing job for this key | Result of a new request |
|---|---|
| Active (queued/transferring/paused) | Return that job |
| Done, destination file still present and unchanged, and source not changed (same ETag/revision, or within a freshness window) | Return that job and its receipt |
| Done but file gone/changed, or source changed | New job (may still be instant from cache) |
| Failed or cancelled | New job |
| Caller passes `force: true` | New job |

Each job gets its own random `JobId`; the `RequestKey` is an index column.

States: `Queued → Resolving → Transferring → Verifying → Materialising → Done`, with `Paused`, `Waiting(condition)`, `Failed(kind)` side states. Every transition is persisted before it is reported, so a crash never shows a state the DB doesn't have.

### 4.3 Transfer scheduler (our code)

- **Resolve first:** HEAD (fall back to `GET Range: bytes=0-0`) to learn size, `Accept-Ranges`, validators, final URL and filename.
- **Segments:** start with N connections (default 8, capped per host), then **dynamic splitting**: a free connection takes part of the segment that would finish *last*, cut by measured speed so both ends finish together. A connection that goes silent, or is far slower than the rest at the end of a file, loses its segment to a new one. One algorithm, not several modes. Details and measurements: [engine-speed.md](engine-speed.md).
- **Mirrors:** a request may name other addresses of the same file (`mirrors`, `ndm get --mirror`). Each must prove to serve it before parts are fetched from it.
- **Range correctness:** each segment request carries `If-Range` with the ETag/Last-Modified. A response is accepted only if:
  - `206` with `Content-Range` whose start **equals** the requested offset; or
  - `200` and the segment starts at 0 — then the job falls back to a single connection and all other segments are cancelled.
  Anything else is a protocol error for that segment.
- **Validator change mid-download** (ETag differs) → restart the job from zero, never stitch two versions.
- **Redirects and job headers:** the engine follows redirects itself (max 10, never https → http) and picks the headers anew for every request and every hop, also for part requests and resumes that go straight to the persisted final URL.
  - *Secret* headers and a `user:password@` in the URL go only to the origin of the job's own URL: same scheme, host **and** port. Every header counts as secret but a few harmless ones (`ndm-types`, `headers.rs`: `User-Agent`, `Accept`, `Referer`, …), because a site can name its login header anything. The API redacts the same ones. An http → https upgrade or a move to a subdomain is another origin, so give the job the final address if it needs them there.
  - The harmless headers go to every origin, but of a `Referer` another origin learns only the origin, and nothing goes from https to http. NDM adds no `Referer` of its own, since the original URL may hold a token.
  - A public address may not redirect to this computer or its networks.
  - Cookies given as job cookies live in the job's jar, which has its own host rules.
- **Writes:** positional writes into a preallocated `.part` file; segment progress checkpointed to SQLite every few MB/seconds (after `fdatasync` of that range).
- **Hashing is the user's choice, off by default** (`Policy::hash`, `ndm get --hash`, the setting `checks.compute_hashes`). It always runs when needed: an expected digest, a cache-only job, or a site that publishes a checksum to compare with. Without it the receipt has no digests and the file is not entered in the cache (§4.5, keyed by digest).
- **How it hashes:** SHA-256 and BLAKE3 are computed by a hasher that follows the **contiguous write frontier**: it reads bytes from the file in order as soon as everything before them is written, so most hashing overlaps the download, and the final verify only covers the tail. (Segments finish out of order and dynamic splitting makes boundaries arbitrary, so per-segment hashes can't be combined into a whole-file digest.) The hasher state is checkpointed so a resume doesn't rehash from zero.
- **Rate limiting:** governor buckets at three levels (global, host, job); time-window caps come from the automation scheduler.
- **Host politeness:** per-host connection cap, honours `Retry-After`, backs off on 429/503.

### 4.4 Error policy (explicit table, not scattered checks)

| Class | Examples | Action |
|---|---|---|
| Transient | timeouts, resets, 408, 429, 500, 502, 503, 504 | Retry segment with exponential backoff + jitter (backon), honour `Retry-After`; job keeps going while any segment progresses |
| Auth/expired link | 401, 403, signed-URL expiry | Ask the source driver to refresh (HF/S3/GitHub can re-sign); else `Failed(NeedsInput)` with a "refresh link" action (browser ext can supply a new URL) |
| Permanent | 404, 410, 451, TLS validation failure | `Failed(Permanent)`, no retries |
| Range not satisfiable | 416 | Re-resolve once; if size shrank → restart; else fail |
| Integrity | hash mismatch | A whole-file digest can't say which bytes are wrong, so re-fetch the whole file once (single connection, fresh validators). If it still mismatches, fail with both hashes in the receipt. Where piece hashes exist (torrents, mesh swarm pieces, iroh-blobs) re-fetch only the bad pieces |
| Local | disk full, permission | `Waiting(DiskSpace)` / `Failed(Local)` with the path |

Retry budgets are per job (time and attempt based), configurable, and always on by default.

### 4.5 Content-addressed cache

```
<cache>/blobs/blake3/ab/cdef…        immutable, read-only
<cache>/tmp/<job-id>.part           in-flight
```

Materialisation rule (hard links are never used, because editing the destination would silently change the cache):

| Situation | What happens |
|---|---|
| Cache and destination on a filesystem with reflinks (APFS, Btrfs, XFS, ReFS) | Blob stays in cache; destination is a reflink (copy-on-write, no extra space) |
| No reflink support, cache mode **on** (default for agent/CLI jobs and `cache only` jobs) | Blob stays in cache; destination is a full copy (costs disk, user can see this in settings) |
| No reflink support, cache mode **off** (default for consumer app downloads) | File is moved to the destination and indexed **in place** (path + size + mtime + digest). Later dedup hits copy from it if it is still unchanged |

- Only downloads whose digests were computed enter the cache (§4.3: off by default).
- A request whose `expect` digest, or whose resolved source (same URL + ETag, same HF revision + file, same torrent infohash + file), already maps to a valid blob or in-place file completes instantly.
- In-place entries are re-checked (size + mtime, digest on demand) before reuse; a changed file is dropped from the index.
- Garbage collection: LRU over blobs not referenced by a live destination, size cap set by the user.
- Fleet mode: the same index is offered to LAN peers over iroh, so other machines fetch the blob locally (§7).

### 4.6 Persistence

One SQLite file per profile, WAL mode, schema migrations in code:

| Table | Contents |
|---|---|
| `jobs` | request JSON, state, timestamps, priority |
| `segments` | job_id, start, end, done, hash state |
| `blobs` | digest, size, path, refcount, last_used |
| `sources` | normalised source → blob digest (dedup index) |
| `receipts` | finished job summary (also written as `.ndm.json` next to the file if the user wants) |
| `events` | append-only audit log (feeds SSE replay and fleet audit export) |
| `settings` | typed key/value, versioned |
| `group_log` | Mesh: signed membership entries (add/role/remove), device names and keys |
| `swarm_pieces` | Mesh cooperative jobs: piece index, holder devices, claims, signed piece hashes. *`ndm-swarm` keeps this in a journal beside the `.part` file instead* |
| `client_tokens` | Local API clients (desktop app, CLI, each MCP/agent config) with scopes and the agent policy that applies to them |

Cookies and login headers are kept in this database, which only the person's own account can read, and erased when the download finishes. Of access tokens only a hash is stored. *Not built: keeping them in the OS keychain.*

## 5. Platforms

### 5.1 Desktop (GPUI) [decided 2026-12-18]

Two UIs: **GPUI on desktop**, **Kotlin/Compose on Android** (§5.3). No iOS.

Why GPUI:
- **All Rust, no webview.** The GPUI app uses the same Rust types as the daemon through `ndm-client` and the same `ndm-view` presentation logic as Android, so there's no second language on desktop.
- **Separate daemon process (decided 2026-12-18).** The app never hosts the engine:
  - agents' downloads keep running when the window or app is closed;
  - a GPU/driver crash in the UI can't take downloads down;
  - GPUI's own async executor and the engine's tokio runtime never share a process, so no runtime bridge is needed;
  - the desktop app uses exactly the API agents use, which keeps that API complete.
- **Native GPU rendering** (Metal / DirectX / Vulkan), proven by Zed on macOS, Windows and Linux; low idle memory compared with a webview.
- **Apache-2.0**, now released as a standalone project (moved out of Zed's monorepo, Dec 2026) **[S]**.
- **gpui-component** (Longbridge, Apache-2.0) supplies the widget set, including **virtualised table and list** for the 10,000-row job list; Longbridge ships its commercial desktop app on it **[S]**.
- **Accessibility:** GPUI's docs say it builds an AccessKit tree on macOS (VoiceOver), Windows (UI Automation) and Linux (AT-SPI/Orca) **[S, from fork docs — verify upstream]**. Every list row needs a stable `ElementId` so screen readers track rows across updates.

What Tauri gave us for free that we now assemble from separate, maintained crates:

| Need | Adopt | Licence | Notes |
|---|---|---|---|
| Tray / menu-bar icon | **tray-icon** (Tauri project) on Windows/macOS; **ksni** (StatusNotifierItem over D-Bus) on Linux **[K]** | MIT/Apache; ksni **[verify]** | tray-icon's Linux backend needs a GTK loop, ksni avoids that |
| Single instance + "open this link in the running app" | A second launch of the app (or a `magnet:` click) sends its argv/URL to the daemon over the local socket and exits; the daemon tells the running UI to show it | — | Comes free with the separate-daemon design |
| `magnet:` / `ndm:` handlers, `.torrent` association | Registered by the installer (Windows registry, macOS `Info.plist` `CFBundleURLTypes`, Linux `.desktop` `x-scheme-handler`); macOS URL-open events through GPUI's app callbacks **[K, verify API]** | — | |
| Start at login | **auto-launch** **[K]** | MIT **[verify]** | |
| Notifications | **notify-rust** (Linux, macOS); **tauri-winrt-notification** (Windows) **[K]** | MIT/Apache | |
| Installers | **cargo-packager** (CrabNebula / Tauri working group; MSI, NSIS, DMG, AppImage, deb) **[S]** | Apache/MIT | Framework-agnostic |
| Auto-update | **cargo-packager-updater** with a signed static feed **[S]** | Apache/MIT | No server logic |
| File dialogs | **rfd** **[K]** | MIT | Unless GPUI's own platform prompts suffice |

Risks we accept, and how we contain them:
- **Young public API** (standalone release is weeks old; expect breaking changes). Pin GPUI and gpui-component versions; keep all engine logic out of the UI crate so a UI rewrite never touches the core; upgrade deliberately once per quarter.
- **Smaller ecosystem than web/Compose.** Budget time for custom widgets (speed graph, segment map).
- **Linux GPU/driver variance.** Test on Wayland and X11, Intel/AMD/NVIDIA; GPUI needs a Vulkan-capable GPU on Linux **[K, verify]**.
- Fallback if GPUI stalls: the UI is only a client (`ndm-client` + `ndm-view`), so Slint or Tauri can replace it without core changes.

Shell behaviour:
- Closing the window leaves the tray app running; quitting the app leaves the daemon running; the tray menu has "Quit NDM completely". Optional start at login registers the daemon service and the tray app.
- Version handshake on connect: the app refuses to drive a daemon with an incompatible API version and offers to restart it after an update.
- The installer/updater replaces both binaries together and restarts the daemon only when no transfer is mid-checkpoint.
- Signed installers: MSI/NSIS (Windows, Authenticode), DMG + notarisation (macOS), AppImage/deb (+ Flathub manifest) (Linux).

### 5.2 Browser extension

- MV3 service worker intercepts `downloads.onCreated` and context-menu "Download with NDM".
- Sends URL, referrer, relevant cookies (only for the target host), and user agent to the local daemon through **native messaging** (no open localhost port needed for this path).
- Can answer a daemon "refresh link" request by re-resolving the original page.

### 5.3 Android (Kotlin + Jetpack Compose) [decided 2026-12-18; iOS dropped]

- **No iOS.** With Android as the only mobile target, Kotlin Multiplatform's sharing has nothing to share with, so the app is plain Android Kotlin with **Jetpack Compose**. (If iOS ever returns, the Kotlin code can be moved into a KMP `shared` module then.)
- **Rust core binding:** **UniFFI**'s own Kotlin bindings (Mozilla-maintained; used in Firefox for Android). No community KMP layer needed.
- Core compiled with `cargo-ndk` (Android: `aarch64`, `armv7`, `x86_64`).

**Android background execution:**
- Android 14+: user-started downloads run as **user-initiated data transfer jobs** (JobScheduler), which the system expects for this exact use case.
- Older versions: foreground service of type `dataSync`. Android 15 limits `dataSync` foreground services to about 6 hours per day, so long jobs must be able to hand over to a job or pause/resume cleanly.
- Scheduled/conditional downloads: WorkManager constraints (unmetered network, charging).
- Files: app-specific dirs + MediaStore for Downloads; Storage Access Framework for user-chosen folders (no broad storage permission).
- Share-sheet intent filter for links; Quick Settings tile; Glance widget.
- Play build: `--no-default-features --features play` (no media plugin). Direct-APK build may enable more.

### 5.4 Headless / server

- `ndm daemon` with systemd unit, launchd plist, Windows service wrapper.
- Config via TOML + env vars; Prometheus metrics endpoint; Docker image published to GHCR.

### 5.5 Shared presentation logic (`ndm-view`) [decided 2026-12-18]

The two UIs share no UI code, so everything that is *not drawing* lives once, in Rust:

| In `ndm-view` | Left to each UI |
|---|---|
| Live job list model: apply event streams (local + every mesh device) → sorted, filtered, grouped rows with stable row IDs and a device column | Layout, widgets, theming |
| Row display state: status label, progress fraction, speed and ETA (smoothed), size formatting, error text and suggested action | Gestures, keyboard shortcuts, animations |
| Search and filters (state, category, source type, date), saved views | Platform dialogs, notifications, tray/tiles |
| Add-download form logic: URL/magnet parsing, filename and destination suggestion, validation messages | |
| Settings schema: typed options, defaults, constraints, grouping for the settings screen | |
| Localised strings and plural rules (**fluent-rs**, Mozilla, Apache/MIT **[K]**) | |

How each UI uses it:
- **GPUI:** calls `ndm-view` directly as a Rust crate; it is fed by `ndm-client`'s event stream.
- **Android:** `ndm-view` is exported through UniFFI as plain data records plus a listener callback; Compose observes it via a thin `StateFlow` wrapper. It's fed by the in-process engine's events.
- `ndm-view` is pure and synchronous (events in, view state out), with no I/O and no async runtime, so it is easy to unit-test and identical on both platforms.
- Update rate is capped (e.g. 4 Hz per visible row, batched) inside `ndm-view`, so neither UI gets flooded by progress events.

## 6. Interfaces

### 6.1 Local REST API

- Primary transport is a **Unix domain socket** (Linux/macOS, in the user's runtime dir, mode 0600) or a **named pipe** (Windows, per-user ACL), used by the desktop app, CLI and MCP through `ndm-client`. A TCP listener on `127.0.0.1` is optional, for tools that can only speak HTTP; random bearer token stored in the user's config dir; CORS closed.
- Resources: `POST /jobs` (optional `device`, `cooperative`), `GET /jobs/{id}`, `POST /jobs/{id}:pause|resume|cancel`, `GET /events` (SSE, resumable with `Last-Event-ID`), `GET /cache`, `GET /receipts/{id}`, `GET /devices`, `POST /devices:pair`.
- **Policy is enforced in the daemon, per client.** Each client (desktop app, CLI, each MCP/agent setup) gets its own token with scopes; agent policy (allowed hosts, size caps, destination roots, mesh use) is attached to the token, so a process can't bypass it by talking to the socket directly instead of going through `ndm mcp`. The socket's file permissions keep other OS users out; same-user malware is out of scope for any local tool, but scoped tokens limit what a leaked agent config can do.
- OpenAPI spec generated from code (utoipa) and published, so any agent framework can generate a client.

### 6.2 MCP server (`ndm mcp`)

*Built 2026-12-23 without `cache_lookup` and resources; what exists, with the limits per agent: [agents.md](agents.md).*

Tools (small, stable, typed):

| Tool | Purpose |
|---|---|
| `download` | Start (or find existing) job; returns `job_id`, dedup hit or not. Optional `device` (run on another device in the user's mesh) and `cooperative: true` (use all devices) |
| `devices` | List mesh devices with online state, network type, free space |
| `status` | State, bytes, speed, ETA |
| `wait` | Block until done/failed or timeout; returns receipt |
| `list` | Recent/active jobs, filterable |
| `cancel`, `pause`, `resume` | Control |
| `verify` | Hash a local file or check it against an expected digest |
| `cache_lookup` | "Do I already have this?" by digest or source |

Resources: receipts as MCP resources. Transports: **stdio** (default, for local agent configs); **Streamable HTTP** only on localhost by default, or on a LAN/fleet address when an admin enables it with auth. Remote access for cloud chat apps is a later, separate design (product §4.5). Agent policy (allowed hosts, max size, destinations under a root, mesh use) is enforced by the daemon per token (§6.1) — agents get powerful, not unlimited.

### 6.3 CLI

`ndm get <src> [-o dest] [--sha256 …] [--wait]`, `ndm ls`, `ndm status <id>`, `ndm cache gc`, `ndm daemon`, `ndm mcp`, `ndm doctor`. JSON output with `--json` for scripts.

### 6.4 Plugins

- **Phase 1:** desktop "media" plugin = process runner around `yt-dlp` (kept up to date by NDM, see `updater.md`); picture and sound are joined by `ndm-hls`. Not shipped in Play builds.
- **Phase 3:** source plugins as **WebAssembly components** run with **wasmtime** (Apache-2.0), with only capabilities the user grants (HTTP to declared hosts, no filesystem). Sandboxing makes a third-party marketplace safe — unlike Gopeed's JS engine or hard-coded site hacks.

## 7. Server side: static files and relays (no NDM servers in the data path, except encrypted relay fallback)

Users never pay and nothing is licence-gated, so the client has **no licence checks, no billing SDKs, no account requirement**. NDM runs no coordinator, billing or dashboard: the only server-side piece is capped relays for Mesh. There is no peer-sharing with strangers (the publisher-paid "NDM Network" was dropped 2026-12-19).

### 7.1 File checks: site signatures and checksum files (zero upkeep)

Reworked 2026-12-19. The first design had NDM ship a signed list of registered publishers (product R2); that needed a root key and someone to maintain the list, and was dropped. Nothing in this section is run, signed or renewed by NDM.

```
 Site ──signs──► Manifest at https://<host>/.well-known/ndm-manifest.json   (carries its own hybrid public key)
 Site ──publishes──► name.sha256 / SHA256SUMS / ... next to the download

 NDM client: download as usual → ask the SAME host for both (≤ 1 MiB, 10 s, no cookies, no job data)
             manifest: first key seen for the domain is pinned (TOFU); later manifests must use it
                       or carry a rotation statement signed by it; any other key is reported, not trusted
             checksum file: the digest listed for this exact name
          → "Signed by example.org" / "Matches the SHA-256 published next to it" / mismatch warning / nothing
```

| Piece | Adopt | What we write |
|---|---|---|
| Manifest signing | Hybrid **Ed25519 + ML-DSA-65** (§7.4); the `ndm-pubtool` binary for sites | Manifest format ([publisher-manifest.md](publisher-manifest.md)), key rotation |
| Pins | The store's `settings` table (domain → keys, first seen; highest serial per domain) | Trust-on-first-use rules, "trust the new key" |
| Client check | `ndm-publisher` crate (pure verification; fetching is injected) + `ndm-engine` (HTTP, limits, switches) | Manifest and checksum-file parsing, matching, the one result per download |

Both checks are on by default and can be switched off (`checks.site_manifest`, `checks.checksum_files`). They prove a file is what its site published and that the site's key has not silently changed, **not who the site is**; signature files (`.asc`, `.sig`) are not checked. Everything is verified client-side and nothing is uploaded: no download history leaves the device, and no NDM server sees which files a user fetched. Details, wording and threat notes: [file-checks.md](file-checks.md).

### 7.2 Other services

| Feature | How | Our server cost |
|---|---|---|
| File checks (§7.1) | A site may host a signed manifest at a well-known URL on its own domain; the client pins the first key it sees (trust on first use) and also reads checksum files beside downloads. No registration, nothing for NDM to run | None |
| NDM Mesh (§7.3) | Devices paired by QR code; iroh connects them directly; relays only when direct fails, bulk relay traffic capped | Relay bandwidth (capped) + discovery |
| LAN cache (fleet) | iroh peers on the LAN advertise blob digests; fetch from a peer before the internet | None |
| Sync (settings/history) | **Over the mesh, device to device** (signed, append-only change log per device; merged on each device). No server storage at all. A device that is offline catches up when it next sees any other group member | None |
| Partner destinations (R4) | Static signed JSON list of "save to…" integrations bundled with releases; referral parameter added only when the user picks one | None |
| Updates | Static signed files on a CDN/object store | Storage/egress for installers |
| Sponsorships (R3) | GitHub Sponsors / Open Collective | None |

### 7.3 NDM Mesh — the user's devices as one private swarm (product §4.4)

*The basics (pairing, group, remote downloads, file pull) were built 2026-12-23; what exists, how it differs from the text below, and what is missing: [mesh.md](mesh.md).*

**Design choice: BitTorrent's swarm model, not BitTorrent's wire protocol [decided 2026-12-18].**

What we take from BitTorrent:

| BitTorrent idea | In NDM Mesh |
|---|---|
| File split into a fixed piece grid | 8 MiB pieces, aligned to BLAKE3's chunk tree (power-of-two size), so piece hashes combine into the whole-file BLAKE3 root |
| No central server; every peer uploads and downloads | Every participating device both fetches pieces and serves them to the others. Any device can drop out; the job survives while one device continues |
| `bitfield` / `have` messages | Each device announces which pieces it holds; announcements are pushed as pieces land |
| `request` / `piece` | Devices pull missing pieces from whichever peer has them |
| **Web seed** (BEP 19: an HTTP server acting as an always-available seed) | The original source (HTTP/S3/HF URL) is treated as a web seed every device can pull ranges from |
| Rarest-first | Between devices: fetch the piece the fewest devices hold. From the web seed: fetch pieces *no* device holds or has claimed |
| Endgame mode | The last few pieces are requested from several lanes at once; the first to arrive wins, others are cancelled |
| Seeding after completion | A device that has the whole file is a seed for the rest of the group — this is how "get it on the phone from the PC" (M2) works. Because a finished file's BLAKE3 root is known, M2 uses **iroh-blobs** (verified, resumable) rather than the swarm protocol |

What we deliberately don't take, and why:

| BitTorrent part | Why not | Instead |
|---|---|---|
| `.torrent` / info-dict with all piece hashes up front | For an HTTP source nobody knows the piece hashes until a device has downloaded the piece | Piece hashes are computed by the device that fetched the piece from the web seed, **signed with its device key**, and announced with `have`. Receivers recompute and compare. Once all pieces exist, the BLAKE3 root is computed from them, and the final sequential verify (§4.3) checks the publisher's digest if one is known |
| Wire protocol (TCP/uTP), MSE "encryption" | MSE is obfuscation, not authenticated encryption; no peer identity | iroh QUIC with mutually authenticated, post-quantum TLS (§7.4) |
| Public trackers, DHT, peer exchange | Would announce the user's devices and files to the internet | Peers are only members of the signed device group; discovery is limited to the group (§7.4) |
| Tit-for-tat choking | Exists to stop strangers freeloading; all peers here are the same user | No choking. Instead, a per-device **policy**: bandwidth caps, metered/battery rules, "never use this device" |
| Duplicate web-seed fetches tolerated | Origin bandwidth and per-IP limits matter here | A device **claims** a piece before fetching it from the web seed; claims expire if no progress |

Lanes (from the earlier design, still needed): devices are grouped by **public IP fingerprint**. Only one device per lane fetches from the web seed at a time (the others on the same line add nothing); every device can still swap pieces with every other at LAN speed. Torrent jobs don't use Mesh fetching; they already have their own swarms.

As built, with measurements and what a transport must provide: [cooperative-download.md](cooperative-download.md).

**Job lifecycle in the swarm:**

1. The device where the user (or an agent) starts the job resolves the source once and creates a **swarm manifest**: source, size, validators (ETag/Last-Modified), piece size, targets (which devices should end up with the file), signed by that device. It is sent to online members.
2. Each willing member joins according to its policy and starts: claim → fetch from web seed → hash → sign → `have`, and request pieces it's missing from peers (rarest-first).
3. Target devices assemble pieces in a `.part` file via positional writes; non-target devices keep pieces only in a temporary area and delete them when the targets report completion.
4. Safety valves: a device getting 401/403 while others succeed → source is session- or IP-bound → it stops fetching from the web seed (it can still relay pieces). A validator change on any device → the manifest is invalidated and the job restarts — versions are never mixed.
5. The receipt records which device fetched which pieces.

**Other mesh functions** (same connections, same RPC service in `ndm-mesh`):

| Message | Purpose |
|---|---|
| `SubmitJob { request, target_device }` | M1: start a job on another device (secret *references* are resolved on the target; one-time cookies only if the user forwards them) |
| `JobEvents { since }` | M4: stream of job state; merged in `ndm-view` into the "All devices" list |
| `Control { job_id, pause/resume/cancel/move }` | Remote control |
| `Swarm { manifest, bitfield, have, claim, request, piece, cancel }` | The swarm protocol above |
| `Capabilities` | Network type, public-IP fingerprint, power state, free space, policy |

The local API and MCP gain optional `device` and `cooperative` fields; without them, jobs run locally as before.

**Connectivity and cost:** iroh connects devices directly (mDNS on the LAN, hole-punching across NATs). When no direct path exists, traffic goes through an **iroh relay**, which only sees encrypted bytes. Control and swarm messages may always use relays (tiny); bulk piece/file transfer through *our* relays is capped per group per month **[A, set from real costs]**; users and companies can run their own relay with no cap.

**Android limits (honest):** Android stops background apps, and we have no push server, so the phone is reachable only while NDM is open or running a job.
- Phone → PC (M1) and phone pulling from PC (M2) always work, because the user starts them on the phone.
- PC → phone ("send to my phone") is queued on the PC; the phone picks it up next time NDM opens, or via a periodic WorkManager check (Android's minimum is about 15 minutes). Instant delivery would need Firebase Cloud Messaging through a small push relay of ours (metadata only) — an optional later addition.
- The phone joins a cooperative swarm only when the user started it on the phone (it runs as a user-initiated data transfer job), on an unmetered network and not when low on battery by default; never a standing relay.

### 7.4 Mesh security [decided 2026-12-18]

**Threat model and controls:**

| Threat | Control |
|---|---|
| Someone on the same Wi-Fi, the ISP, or a relay reads or changes traffic | All mesh traffic is QUIC + TLS 1.3 with **hybrid post-quantum key exchange (X25519MLKEM768)**, mutually authenticated by device keys. Relays and discovery servers see only encrypted bytes |
| Traffic recorded today, decrypted later with a quantum computer ("harvest now, decrypt later") | Hybrid ML-KEM key exchange on every mesh connection, **required** (no classical fallback between NDM devices) — see crypto policy below |
| An outsider joins the group | Pairing needs physical access: QR code with a one-time 256-bit secret, valid ~2 minutes, single use; both screens show a short confirmation code the user compares; the existing device must approve |
| Impersonating a device (now or after quantum computers exist) | Two independent keys per device: the iroh Ed25519 key (transport) **and** an ML-DSA-65 key (application). After the TLS handshake, both sides sign the TLS channel-binding value with ML-DSA; a peer must pass both checks |
| Forged group membership list | Membership is an append-only log; every entry (add, rename, role change, removal) carries a **hybrid Ed25519 + ML-DSA-65 signature** from an admin device. Removal always wins over a concurrent add |
| Lost or stolen device | Remove it from any other admin device → signed tombstone spreads; everyone rejects its keys. Device keys live in hardware-backed storage where possible (Android Keystore/StrongBox, TPM, Secure Enclave on Mac); since those don't support ML-DSA yet, the ML-DSA key is encrypted with a hardware-backed AES key |
| A compromised member (e.g. malware on the phone) abuses the PC | **Per-device roles:** `admin` (manage group), `member` (submit jobs, swarm, pull files), `receive-only`. Remotely submitted jobs obey the target device's agent/remote policy: allowed destination roots, size caps, never executed, OS quarantine flags kept, notification on the target. `FetchBlob` only serves files NDM itself downloaded, never arbitrary paths |
| Malicious or corrupted pieces | Piece hashes signed by the fetching device and recomputed by every receiver; whole-file verify at the end; a device whose pieces fail is excluded from the job and flagged |
| Replay, flooding | Nonces and sequence numbers on all control messages, per-peer rate limits and connection caps |
| Discovery leaking who/where | Public address discovery for iroh is off by default; devices find each other via the group's own rendezvous (mDNS on LAN, our relay/discovery service only for group members' node IDs). Node IDs are never published to public DHTs |
| Our own servers being compromised | They never hold keys, membership or content; worst case is denial of service or metadata (IP, timing) |
| Forwarded browser cookies leak | Only when the user ticks "send my login for this download"; sent inside the PQ channel, held in memory on the target, deleted when the job ends |

Every remote action is written to the target device's audit log (`events` table) and visible in the UI.

**Crypto policy (applies to all of NDM, not just Mesh):**

| Use | Algorithm | Library | Notes |
|---|---|---|---|
| Key exchange: mesh (NDM↔NDM) | **X25519MLKEM768**, required | rustls with **aws-lc-rs** provider + `prefer-post-quantum`; iroh with its `tls-aws-lc-rs` feature **[S]** | Restrict the kx group list to the hybrid group so there is no downgrade (iroh 1.7 allows this, tested: [mesh.md](mesh.md)) |
| Key exchange: HTTPS to websites | X25519MLKEM768 preferred, classical fallback | rustls + aws-lc-rs (offered by default in recent rustls) **[S]** | We can't force websites; most large CDNs already support it |
| Device authentication | Ed25519 (iroh) **+** ML-DSA-65 (app layer, channel-bound) | aws-lc-rs ML-DSA once its API is stable, else **libcrux** (formally verified) **[S, verify]** | iroh itself has no PQ signatures yet **[S]**. Avoid RustCrypto `ml-dsa` until audited — it had 2026 verification bugs **[S]** |
| Long-lived signatures: group log, site manifests (trust on first use), update feed | Hybrid **Ed25519 + ML-DSA-65** (both must verify) | Same | Long-lived trust roots are where forged-signature risk lasts longest |
| Short-lived signatures: piece hashes | Ed25519 | ed25519-dalek | Cheap, high-volume, useless to forge after the job; upgrade path kept |
| Symmetric encryption: sync blobs, keys at rest | XChaCha20-Poly1305 or AES-256-GCM with 256-bit keys | aws-lc-rs / RustCrypto AEADs | 256-bit symmetric keys are considered quantum-safe; group sync key is distributed only over PQ channels, so no public-key encryption at rest is needed |
| Hashing | BLAKE3, SHA-256 | blake3, sha2 | Quantum-safe at these sizes |
| Pairing by typed code (no camera) | CPace PAKE inside the PQ-TLS channel | **[verify a maintained crate]** | Classical, but only authenticates a live, minutes-long pairing; confidentiality still comes from the PQ channel |

Rules:
- **Crypto agility:** every key, signature and message format carries an algorithm ID and version, so algorithms can be swapped without breaking old groups.
- **Hybrid, not PQ-only:** ML-KEM and ML-DSA are new; pairing them with X25519/Ed25519 means an attacker has to break both.
- **One crypto provider for TLS and post-quantum primitives:** aws-lc-rs (it also builds for Android with the NDK). Ed25519 stays on ed25519-dalek where iroh requires it.

Costs: X25519MLKEM768 adds about 1 KB per handshake in each direction and aws-lc-rs is a heavier dependency than ring **[S]** — negligible for a download manager.

## 8. Security and privacy

- Strict TLS everywhere (platform verifier); no downgrade, no "ignore errors" switch outside an explicit per-host developer override. Hybrid post-quantum key exchange everywhere it's available, required between NDM devices (§7.4).
- Local API: token auth, localhost/socket only, request-size limits; MCP policy limits (§6.2).
- Cookies scoped to the host they came from; never written to logs.
- Downloaded files never executed. *Not built, and needed before a Windows or macOS release: the mark that a file came from the internet (`com.apple.quarantine`, Mark-of-the-Web).*
- Crash reports opt-in and scrubbed of URLs, paths and headers.
- Supply chain: `cargo-deny` (licences + advisories). *Not built: reproducible release builds.*
- Mesh: full threat model and post-quantum crypto policy in §7.4.

## 9. Engineering process

- **CI** (GitHub Actions): fmt, clippy, tests on Linux/macOS/Windows; `cargo-deny check licenses advisories`. Fuzz targets are in `fuzz/` and run by hand.
- **Test server fixtures** with wiremock covering every way a server can misbehave: 200-instead-of-206, wrong `Content-Range` start, missing length, changing ETag, redirects, `Retry-After`, slow-loris, truncated bodies.
- **Releases:** `cargo-dist` for CLI/daemon (Homebrew, winget, shell installers); cargo-packager for the desktop app; Gradle for Android.
- **Dependency updates:** Renovate weekly, grouped.

## 10. Sources
- Post-quantum: [iroh PQ handshakes](https://iroh.computer/blog/iroh-post-quantum-handshakes), [rustls PQ key exchange (ISRG)](https://www.memorysafety.org/blog/pq-key-exchange/), [rustls defaults](https://docs.rs/crate/rustls/latest/source/src/manual/defaults.rs), [Cloudflare PQC support list](https://developers.cloudflare.com/ssl/post-quantum-cryptography/pqc-support/index.md), [State of PQ crypto in Rust (Project Eleven)](https://www.projecteleven.com/blog/the-state-of-post-quantum-cryptography-in-rust-the-belt-is-vacant), [RUSTSEC-2026-0166](https://rustsec.org/advisories/RUSTSEC-2026-0166), [CVE-2026-24850](https://nvd.nist.gov/vuln/detail/CVE-2026-24850), [X-Wing draft](https://datatracker.ietf.org/doc/draft-connolly-cfrg-xwing-kem/)
- BitTorrent web seeds: [BEP 19](https://www.bittorrent.org/beps/bep_0019.html)

- librqbit (Apache-2.0 in 7.x Cargo.toml): [lib.rs/crates/librqbit](https://lib.rs/crates/librqbit), [github.com/ikatson/rqbit](https://github.com/ikatson/rqbit/)
- GPUI standalone: [Zed blog](https://zed.dev/blog/gpui-own-repository), [AlphaSignal](https://alphasignal.ai/news/zed-spins-off-gpui-0-3-0-as-a-standalone-open-source-rust-ui-framework); accessibility docs (fork mirror): [open-gpui a11y](https://docs.rs/open-gpui/0.1.0/open_gpui/_accessibility/)
- gpui-component (Apache-2.0, virtualised table/list, Longbridge Pro): [GitHub](https://github.com/longbridge/gpui-component), [docs](https://longbridge.github.io/gpui-component/)
- cargo-packager + updater: [GitHub](https://github.com/crabnebula-dev/cargo-packager), [docs](https://docs.crabnebula.dev/packager/)
- Tauri 2 stable and mobile status: [Tauri 2.0 stable](https://v2.tauri.app/blog/tauri-20/), [Tauri 2.0 RC (mobile not yet first-class)](https://v2.tauri.app/blog/tauri-2-0-0-release-candidate/)
- rmcp, the official Rust MCP SDK: [docs.rs/rmcp](https://docs.rs/crate/rmcp)
- Gopeed extension engine (comparison for §6.4): [dev.to review](https://dev.to/pickuma/gopeed-review-a-fast-scriptable-no-bloat-download-manager-for-developers-4e8l)
