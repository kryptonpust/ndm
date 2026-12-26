# NDM browser extension

One Manifest V3 extension for Chromium-based browsers (Chrome, Chromium, Edge, Brave) and Firefox. The code in `src/` is shared; `build.mjs` writes `dist/chromium` and `dist/firefox`, which differ only in `manifest.json` (service worker vs. background script, add-on id vs. key). No dependencies and no bundler: plain ES modules.

It talks to NDM through **native messaging**, so no localhost port is opened. The browser starts `ndm native-host run` (see `crates/ndm-cli/src/native_host/`), which uses the daemon's local API with its own `browser` token.

## What it does

- **Captures downloads.** When the browser starts a download that is large (default 5 MB or more) it pauses it, hands the link to NDM, and removes the browser's copy only once NDM has seen that the site gives it the same file (same size, and not a web page instead of a file). If NDM cannot take it, or the site answers NDM with a login page, a 403 or anything else, the browser's download is resumed, what NDM had just made is removed, and the toolbar button shows a `!` (the popup explains, and offers to share the site's cookies). NDM waits at most 10 s for the site's answer; a download that has not started by then (waiting its turn, a slow server) is taken as it is. Modes: *large only* (default), *every download*, *ask me about large ones*, *none*. A per-site switch (in the popup and in the options) keeps a site's downloads in the browser.
- **Download with NDM** in the context menu of links, videos and audio.
- **Videos on pages** (off until turned on in the popup or the options). Lists the `.m3u8`, `.mpd` and whole video files (`.mp4`, `.webm`, ...) a tab asks for, with a count on the toolbar button. It only watches (`webRequest` without blocking), by the address alone: no content scripts, no page content. The pieces of a video are not listed, the sizes of one film are one entry, and nothing on YouTube's hosts is. The likely main video comes first, under the page's title (streamed, and not asked for by another site's frame); the others follow as "often ads and previews". When that cannot be told, none is marked. The list is per tab in `storage.session` and goes when the tab closes or opens another page. A click hands the address to NDM with the page as referrer, the user agent and, if allowed, the cookies. Nothing opens to ask: a video in pieces is saved in the best quality up to 1080p, and a protected or live one is refused with the reason.
- **Popup.** Recent NDM downloads with the segmented progress bar, speed and time left; pause/resume; "Open NDM". If NDM reports that a link no longer works, the row offers **Open the page again to get a new link**: it opens the page the download came from, and the next download you start there replaces the failed one. (NDM cannot yet swap a link into a failed job, so the new link starts a fresh download and the failed entry is removed; see "Not yet" below.)
- **Options.** Mode, size threshold, excluded sites, cookie sharing.
- If the native host is not installed the popup says so in one line and shows `ndm native-host install`.

## Install

In NDM: Settings > Browser extension. NDM carries the extension (`crates/ndm-cli/src/native_host/extension.rs`), so nothing has to be built or downloaded. The row says **Connected** once the extension has reached NDM; it reports when it is installed and each time the browser starts.

- **Chrome on Linux** (Google's own package, in `/opt/google/chrome`): one click. NDM packs the extension, signed with a key made on that computer, and the system asks for the password (`pkexec`), because it goes into `/opt/google/chrome/extensions`. Chrome takes it at its next start, for everyone who uses Chrome there. Chrome's extensions page says that it "can't verify where this extension comes from", as for every extension from outside its store. A newer one needs the password again (**Update** in Settings). Press **Remove** before uninstalling NDM: the two files in that folder belong to the system and would stay.
- **Chrome on Windows and macOS, Chromium, Edge, Brave**: Chrome allows no other way than its store there, so Settings shows three steps ("Load unpacked"). On Linux the folder is `NDM browser extension` in the home folder, elsewhere it is in NDM's data folder. NDM renews its files when the browser starts; they count from the start after that.
- **Firefox** keeps only extensions that Mozilla has signed. This one isn't yet, so Settings can't add it.

On the command line: `ndm native-host add-extension --browser chrome`, `remove-extension`, `status`.

## Install for development

```sh
cd apps/browser-ext
node build.mjs                      # dist/chromium, dist/firefox
ndm native-host install             # registers the host with every browser found (per user, no admin rights)
```

- Chromium family: `chrome://extensions` > Developer mode > Load unpacked > `dist/chromium`. The extension id is fixed by the development `key` in `src/manifest.base.json`: **`kkmpcpgonjhbkbhmjaeeebllklbjbned`**, and `ndm native-host install` already allows it.
- Firefox: `about:debugging` > This Firefox > Load Temporary Add-on > `dist/firefox/manifest.json`. The add-on id is `capture@ndm.dev`.
- `ndm native-host uninstall` removes the manifests and the launcher it wrote.

### Production key and id

The development key is a throwaway public key committed in the manifest (its private half was discarded), only there so unpacked builds get a stable id. For the store build:

1. The store assigns the extension its own id when the first version is uploaded (Chrome Web Store; for self-hosted CRX generate a key pair and keep the private key in the release secrets).
2. Add that id to `CHROME_IDS` in `crates/ndm-cli/src/native_host/install.rs` (keep the dev id while developers still use it, or remove it for release builds) and drop `key` from the store copy of the manifest (the store signs it).
3. Replace `FIREFOX_ID` (in `install.rs` and `build.mjs`) if the add-on gets another id from addons.mozilla.org.
4. `test/package.test.js` and `install.rs`'s tests fail if the key, the ids or the host name drift apart.

Until then `ndm native-host install --extension-id <id>` allows any other Chromium extension id (also written into the launcher so the host's own origin check accepts it).

## Permissions, and why

| Permission | Why |
|---|---|
| `downloads` | See downloads start, pause them, and remove the browser's copy after NDM has the file. |
| `nativeMessaging` | The only way the extension reaches NDM. |
| `contextMenus` | The "Download with NDM" entry. |
| `storage` | Settings and a short list of which downloads came from which page (for "get a new link"). Local to the browser, never synced. |
| `activeTab` | So the popup can read the address of the tab you opened it on, for the per-site switch. Nothing is read from the page. |
| `cookies` (**optional**) | Only requested when you allow a site in the options page or on a failed download, and only usable for the sites you allowed (the extension keeps that list itself). |
| `webRequest` (**optional**) | Only requested when you turn on finding videos. Watches addresses; never blocks or changes a request. |
| Host access `http://*/*`, `https://*/*` (**optional**) | For the cookie permission of one site at a time (the browser asks per site), and for all sites only while finding videos is on. Nothing is granted at install. |

There are no content scripts, no `<all_urls>` or `webRequest` at install, no `tabs`.

## Privacy

- Cookies are read with `chrome.cookies.getAll({url})` for the download's own URL only, only if you turned cookie sharing on **and** allowed that site, and are passed straight to NDM on this computer. The extension never stores or logs them; the host filters them to the download's host once more, and `ndm` never prints them.
- Page addresses are kept in local storage only for the last 100 downloads, to offer "get a new link", for 30 days at most; the popup drops the note of a download NDM no longer has.
- Nothing about a private window is written down, and none of its cookies are sent. A question about one of its downloads (*ask me*) is kept in memory only (`storage.session`).
- In Firefox the cookies are those of the download's or tab's own container.
- A download the browser calls dangerous or has doubts about stays in the browser.
- Videos found on pages are kept in memory only (`storage.session`).
- No analytics, no network access of its own: the extension makes no requests; NDM downloads the file.

## Tests

```sh
npm test            # node --test: pure logic (thresholds, origins, messages, cookies), manifests, host error paths
../../scripts/e2e/browser-ext.sh   # on a host with Chromium: the real thing (see the script header)
../../scripts/e2e/browser-ext-firefox.sh   # the same path in a real Firefox: a large download and a small one
```

## Not yet

- A failed download cannot be given a new link in place (no such daemon endpoint yet): the replacement is a new job.
- The suggested file name is not sent to the daemon as the destination (the daemon names the file from the server's answer).
