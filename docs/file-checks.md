# File checks: site signatures and published checksums

Status: implemented (`crates/ndm-publisher`, `crates/ndm-engine/src/engine/file_checks.rs`; M1 item 7). Replaces the "verified publishers" design of 2026-12-19 morning, which needed an NDM root key and a signed publisher list. **Decision 2026-12-19: nothing here may need upkeep from NDM.** No root key, no list of sites, no onboarding, no renewals, no server.

## What it does, in one paragraph

When an HTTPS download finishes, NDM looks, on the **same host the download came from**, for two things: a manifest the site signed with its own key, and a checksum file published next to the download. If either says the file is what the site published, the details pane says so (and the row gets a check mark). If either says the file is *not* what the site published, NDM says that loudly, with the fix. Otherwise it says nothing. Nothing is ever blocked, renamed, moved or deleted because of a result.

## What it proves, and what it does not

| It proves | It does not prove |
|---|---|
| The file you have is the file the site's own HTTPS domain published (a signed manifest lists its size and digests, or a checksum file beside it lists its digest) | **Who the site is.** "Signed by example.org" means signed by whoever controls example.org's web server's signing key, not that example.org is a company you should trust |
| The site's signing key has not silently changed since NDM first saw it on this computer | That the first key NDM saw was the site's real one. Trust on first use trusts the first sighting; someone who controls the connection or the server at that moment can pin their own key |
| For a checksum file: the host that served the download also serves this checksum | Anything about integrity of the *host*. A checksum next to the file protects against a corrupted or truncated transfer and a bad mirror; it does not protect against a site (or an attacker who controls the site) that publishes a checksum for a bad file |
| | That the software is safe, or that it is the version you wanted |

Signature files (`.asc`, `.gpg`, `.sig`, minisign, cosign) are **not checked**. Doing that would need a keyring of who may sign what, and keeping that keyring up to date is exactly the upkeep this design avoids. NDM never looks for them.

## Traffic and privacy

- One small request per finished HTTPS download for the manifest, and up to four for checksum files, always to **the host the download was requested from** (not to a CDN it redirected to, not to NDM, not to anyone else). `http://` downloads are never checked (an unencrypted answer would prove nothing).
- Only a plain `GET` of a public URL. The URL is the site's origin plus a fixed path (`/.well-known/ndm-manifest.json`) or a sibling of the downloaded file's name: **user info, query strings, fragments, cookies and authorisation headers of the download are never sent.** The `User-Agent` is NDM's usual `ndm/<version>`.
- Each response is limited to 1 MiB and each request to 10 seconds. A redirect is followed only if it stays on the same scheme, host and port (five hops at most); a redirect to anywhere else is not followed, and the other host gets no request.
- A host that has no manifest (`404`, `410`, `403`, or a `200` page that is not a manifest) is **not asked again for 24 hours**. The same holds per checksum file name and directory. A person pressing "Check again" bypasses that memory.
- Two switches in the daemon settings, both **on** by default and independent: `checks.site_manifest` and `checks.checksum_files`. With both off nothing is requested at all.
- BitTorrent downloads are not checked.

## A. Site-signed manifest (trust on first use)

The site publishes `https://<host>/.well-known/ndm-manifest.json` in the format of [publisher-manifest.md](publisher-manifest.md). The manifest carries its own hybrid public key (Ed25519 and ML-DSA-65; **both signatures must verify**, same canonical JSON and domain-separation tags as before, see [publisher-crypto.md](publisher-crypto.md)).

NDM remembers, per site, which key it has seen. The site is the host, or `host:port` for a non-default port (a different port is a different site).

| Situation | What NDM does |
|---|---|
| First manifest ever seen for the site, signatures valid | **Pins the key** (stores the full key, and the time first seen) and continues |
| Manifest signed by a pinned key | Continues. The pin does not change |
| Manifest signed by a new key, with a rotation statement that a pinned key signed (both signatures), for this domain, not expired, naming the new key | Accepted. The pin moves: the old key is replaced by the new one; first-seen time is kept. One step only: a statement signed by a key that is not pinned does not count |
| Manifest signed by a different key, no valid handover | Result `key_changed`: "example.org's signing key changed without a handover; NDM didn't trust the new key." The pin is **kept**; nothing else changes. The same new key is reported again on every check |
| The person says to trust the new key (`ndm verify ID --trust-new-key KEY_ID`, or the details pane's "Trust the new key", or `POST /jobs/{id}/verify?trust_new_key=KEY_ID`) | The check is run again; if the manifest is signed by exactly that key (its own signatures verify), that key **replaces** the pin, first-seen is now, and the site's serial floor starts again from that manifest. A different key id trusts nothing |
| A signature missing or wrong, expired, issued in the future (5 minutes of clock skew allowed), wrong domain, serial lower than one already accepted, malformed | `check_failed` with the reason in words. Nothing is pinned from a manifest that failed any check. A wrong clock shows up here, never as a mismatch |
| The site has a pinned key and now serves no manifest | `check_failed`: "signed a manifest before and no longer serves one". A site that never had one says nothing |

Beyond the signatures, the manifest is compared with the file: if an entry has the same size, SHA-256 and BLAKE3, the result is `site_signed` (whatever URL the bytes came from: they are the site's bytes). If an entry lists the requested or final URL (a `path` on the site, a `url` or a `mirror`) but size or a digest differs, the result is `mismatch`. If the manifest does not mention the file, it says nothing. Extra files on a site never produce a warning.

**Serial rollback.** NDM stores the highest `serial` accepted per site (in the `settings` table, so it survives restarts) and refuses a lower one ("older than one already seen"). Trusting a new key restarts the count. **Expiry** (`expires_at`, at most 400 days after `issued_at`) is the publisher's business: NDM rejects an expired manifest, and nothing renews anything for the site.

**Where it is kept.** The pin of `example.org` is the `settings` row `filecheck.pin.example.org` (JSON: `first_seen` and the keys). No migration was needed.

## B. Published checksum files (no keys)

For a finished download of `https://host/dir/name`, NDM looks in `https://host/dir/` for, in this order:

1. `name.sha256`
2. `name.sha256sum`
3. `name.sha512`
4. `SHA256SUMS`
5. `SHA512SUMS`
6. `sha256sums.txt`

**The first one that exists decides; the search stops there.** If that file lists other files but not this name, nothing is shown (NDM does not go on to the next name). A candidate with **no checksum line at all** (typically an HTML "not found" page that a host serves with status 200) does not count as existing: it is remembered as missing, like a 404, and the search goes on.

**Request cap.** A check makes **at most four requests**. The candidates are taken in the order above and a candidate remembered as missing within 24 hours costs no request. So the first download from a directory asks for 1 to 4, and the names after the fourth are reached on later downloads from the same directory, as the earlier misses are remembered (sidecar names such as `name.sha256` are new for every file, so a site that only publishes `sha256sums.txt` is first found by the third or so download from it; one that publishes `SHA256SUMS` or a sidecar is found at once). "Check again" ignores the 24-hour memory but keeps the cap: it asks the names not remembered as missing first, then the remembered ones with the requests left, so it can reach `SHA512SUMS` and `sha256sums.txt` at once (and a name remembered as missing may then be asked after a later one).

**Formats read.**

- GNU coreutils: `<hex>  <name>` and `<hex> *<name>` (a single space is accepted too), `#` comment lines and blank lines ignored.
- BSD: `SHA256 (name) = <hex>` and `SHA512 (name) = <hex>`.
- A bare single hash, **only** when the whole file is that one hash and it is a sidecar (`name.sha256`, `name.sha256sum`, `name.sha512`). A bare hash in a shared file such as `SHA256SUMS` is not accepted.

The algorithm is told by the digest length (64 hex digits: SHA-256; 128: SHA-512); a BSD label that disagrees with the length is ignored. Hex is compared case-insensitively. A line that does not parse is ignored, so an HTML "not found" page served with status 200 parses as nothing. SHA-1 and MD5 are not accepted.

**Names.** The name looked for is the last path segment of the *requested* URL, percent-decoded. A line matches when its name equals it exactly, or `./name`. A name with a directory in it (`old/name`) does **not** match: a file with the same name in another directory is not this file, and a false mismatch would be the worst error this feature can make.

**Reading the file.** By default NDM does not hash downloads. When the site publishes a SHA-256 or a manifest entry of the same size, NDM reads the finished file once, after it is saved, and keeps the digests on the receipt; when it publishes nothing, the file is not read. No network deadline covers that read.

**SHA-512.** With checksums switched on NDM hashes SHA-256 and BLAKE3 while the file arrives; SHA-512 is not part of that. When a checksum file lists a SHA-512 for this name (and no SHA-256), NDM **re-reads the finished file once** and computes it then. In the same pass it computes SHA-256 again: if that no longer equals the receipt, the file has changed or moved since the download and the result is `check_failed` ("the file has changed on disk since it was downloaded"), never `mismatch`. A SHA-512 is computed only when such a line exists, and the time it takes is **not** counted against the check's deadline (the deadline covers the requests: 30 s for all of them; how long a large file takes to read depends on the file, not the host). A download from a site that publishes only a SHA-512 therefore returns its result after that re-read. This was chosen over adding SHA-512 to the download hasher because the cost (a second pass over a large file) is paid only by the few sites that publish nothing but SHA-512.

## The result on the receipt

One result per download, in the existing `receipt.publisher` field (the wire name of the first design; the type is `PublisherCheck`). When both checks have something, the first in this list wins (a `check_failed` of a **site NDM has a pinned key for**, such as a manifest that was removed or broken, ranks above `site_signed` and `checksum_match`: someone who controls that site's server can break its manifest and publish a checksum for another file; any other `check_failed` ranks below a match):

| `status` | Fields | Shown as |
|---|---|---|
| `mismatch` | `domain`, `source` (`site_manifest` or `checksum_file`), `detail` | `danger`: "This file doesn't match what example.org published. Don't open it; download it again from example.org." The row says "Doesn't match what example.org published" |
| `key_changed` | `domain`, `new_key_id` | "example.org's signing key changed without a handover; NDM didn't trust the new key." and the button "Trust the new key" |
| `site_signed` | `domain`, `key_id`, `first_seen` | `ok` check mark and "Signed by example.org. The file matches what that site signed with its own key." |
| `checksum_match` | `domain`, `algo` (`sha256`/`sha512`), `source_url` | `ok` check mark and "Matches the SHA-256 published next to it on example.org." |
| `check_failed` | `domain`, `reason` | muted: "Couldn't check this file with example.org (reason). This says nothing about the file; use "Check again" to try once more." |
| `none` | | nothing shown (checked; no manifest, no checksum file, or the file is not listed) |

The row shows the check mark only for `site_signed` and `checksum_match`. A failure to fetch (network trouble, a timeout, a server error, a redirect off the host, a file over 1 MiB) is shown as `check_failed` only when a person asked ("Check again", `ndm verify`) or the site has a pinned key; after a download it is silent.

**Compatibility.** Receipts and clients of the first design still work: `receipt.publisher` keeps its name; `verified` (old, read-only, shown as signed) and `not_listed` (read as `none`) still deserialize; an old `mismatch` without `source` reads as a manifest mismatch. New statuses are additions.

## API, CLI, settings

- `POST /jobs/{id}/verify` re-runs both checks (bypassing the 24-hour memory) and returns the job with the new `receipt.publisher`; `?trust_new_key=KEY_ID` trusts the key a `key_changed` result named. It answers `409` when the job has not finished, when it is not a download from an `https` site, or when both checks are switched off.
- `ndm verify ID [--trust-new-key KEY_ID]` prints the result in words; exit status 3 on a mismatch. `ndm info ID` shows it.
- `GET/PUT /settings` has `checks: { site_manifest, checksum_files }`, both `true` by default; applied immediately.
- The desktop details pane has **Check again** for finished downloads from an https site, and **Trust the new key** after a key change.
- The History screen's action (another branch) calls the same endpoint; the Settings screen's toggles for `checks.*` are not placed yet.

## Threat notes

| Threat | Control |
|---|---|
| Attacker controls the site's web server after the first sighting | They cannot sign with the pinned key. They can replay an old genuine manifest (serial and expiry limit that), serve no manifest (said: a pinned site that stops serving one is reported), or serve a different key (reported as `key_changed`, not trusted) |
| Attacker controls the connection or the server at the very first sighting | **Not defended.** That is the cost of trust on first use. HTTPS to the site is the only protection of the first manifest. Stated in the docs and in the wording ("Signed by", never "verified publisher") |
| The site legitimately changes its key | A rotation statement signed by the old key makes it seamless. A lost key means a `key_changed` result and one click (or `--trust-new-key`) on each computer |
| The same signed manifest is replayed for another site | The manifest names its domain and must equal the site it was fetched from |
| Stale or replayed manifest | `expires_at` and the stored highest serial |
| Man in the middle of a check | HTTPS only; the manifest's hybrid signature also has to verify; checksum files have no such protection beyond HTTPS to the same host |
| Hostile response (huge, slow, endless redirect, off-host redirect) | 1 MiB cap, 10 s per request, five same-site redirects, no cross-site redirect, strict JSON parsing (duplicate keys, floats refused), at most 100 000 files in a manifest |
| A site answers `200` with an HTML page for every unknown path | Not a manifest, not a checksum file: nothing is shown, it is remembered as missing, and the search for a real checksum file goes on |
| Attacker who controls a pinned site's server removes or breaks its manifest and publishes a checksum for a swapped file | The pinned site's manifest failure outranks the checksum match: `check_failed` ("signed a manifest before and no longer serves one"), no check mark |
| A false "doesn't match" warning | Mismatch needs positive identification: a manifest entry for this URL, or a checksum line for exactly this name. Case, `./`, `*`, percent-encoding and CRLF are tolerated; names with directories and bare hashes in shared files are not |
| The file is edited after download | A SHA-512 check re-hashes SHA-256 first and reports "changed on disk", never "mismatch". A receipt without checksums can only vouch for the size: an edit that keeps the size shows as a mismatch when checked again |
| Privacy | Same host only, a fixed path, no user info, no cookies, no job data; nothing to NDM; both checks can be switched off |
| One signature library has a bug | Two independent implementations, both must verify (publisher-crypto.md) |
| Quantum attack on Ed25519 later | ML-DSA-65 must also verify |

## For sites that want to publish a manifest

Zero upkeep for NDM: nothing is registered anywhere. A site runs `ndm-pubtool`:

    ndm-pubtool keygen --out site.key             # private seeds, mode 0600: keep it OFF the web server and out of the repository
    ndm-pubtool sign-manifest --key site.key --body body.json --out ndm-manifest.json
    # publish ndm-manifest.json at https://<host>/.well-known/ndm-manifest.json
    ndm-pubtool verify-manifest --file ndm-manifest.json --domain <host>

To change keys, sign a rotation statement with the old key and publish the manifest signed by the new key with it (`sign-rotation`, `sign-manifest --rotation`). Format: [publisher-manifest.md](publisher-manifest.md).

## Not done

- No signature files (`.asc`, `.sig`, minisign) and no keyring, by design.
- No use of a manifest's or checksum file's digest as the *expected* digest before the download finishes; the checks run afterwards.
- The manifest cache (ETag) is in memory only; pins, serials are stored. The 24-hour memory of missing files is in memory only (a restart asks once more).
- The production HTTPS path (including the off-host redirect refusal over TLS) is exercised only over plain HTTP in tests, through a test-only switch (`FileChecksConfig::allow_insecure_http`).
- The checksum search cap (four requests, two names unreachable on the first download from a directory) is a compromise; see above.
- The row says "✓ Signed by <domain>" for a site-signed file and "✓ Matches published checksum" for a checksum match; "✓ Verified" is only for a digest you gave yourself. The details pane has the longer sentence. Settings > Downloads has the two switches ("Check site signatures", "Check published checksum files").
- The host and the file name come from the requested URL, so a download started from a redirecting link (`/download?id=3`) may find no checksum file even though one sits beside the final file.
- The SHA-512 re-read of a large file delays the check's result (and the job slot it holds) until it is done.
- There is no release checklist for NDM: no root key to generate, no list to sign, nothing to renew.
