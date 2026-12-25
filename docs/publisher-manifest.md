# The manifest a site can publish (format v1)

Status: implemented in `crates/ndm-publisher`. **What NDM does with a manifest, what that proves and what it does not, and the threat notes are in [file-checks.md](file-checks.md)**; this page is only the format a site publishes. (An earlier design had NDM keep a signed list of registered publishers; that is gone: nothing here is registered with NDM, and NDM needs no upkeep.)

A site puts a signed file list on its **own domain** at

    https://<host>/.well-known/ndm-manifest.json

The manifest carries its own public key. After a download from `<host>` finishes, NDM fetches it, checks both signatures against that key, and applies trust on first use: the first key seen for the site is remembered, later manifests must be signed by it or carry a handover from it (key rotation, below).

Every signature is **hybrid: Ed25519 and ML-DSA-65, both must verify** (architecture §7.4). One alone is rejected, in either direction.

## Algorithms and encodings

| Thing | Encoding |
|---|---|
| Ed25519 public key | 32 raw bytes, base64url without padding |
| ML-DSA-65 public key | 1952 raw bytes (FIPS 204 `pkEncode`), base64url without padding |
| Signature | Ed25519 64 bytes; ML-DSA-65 3309 bytes; base64url without padding |
| Hashes | lower-case hex, 64 characters (SHA-256 and BLAKE3) |
| Times | Unix seconds, integers |
| Key id | `k1-` + first 32 hex digits of `SHA-256("NDM-KEYID-V1" 0x00 ed25519_pub ml_dsa_65_pub)` |

The key id is derived, never chosen: whoever reads a manifest can recompute it, and a verifier rejects a key whose listed id does not match its bytes. The `k1` prefix is the key-format version (crypto agility: a later `k2-` can name other algorithms).

Algorithm names on the wire: `ed25519`, `ml-dsa-65`. A verifier ignores signature entries with other names but still requires one valid signature of each required algorithm, so a v2 file can add algorithms without breaking old clients that still see both of the old ones.

## Signed bytes (canonical encoding)

The thing that is signed is a JSON object called `body`. Its bytes are made unambiguous like this:

1. The body is parsed into a generic JSON value. **Duplicate object keys, floating-point numbers, integers outside the 64-bit range (i64 or u64), and lone surrogates are errors.** Only objects, arrays, strings, integers, booleans and null are allowed.
2. It is serialised as **JSON Canonicalization Scheme (RFC 8785)** restricted to that subset: no insignificant whitespace; object members sorted by the UTF-16 code units of their names; strings escaped only for `"` `\` and control characters (`\b \t \n \f \r`, others as `\u00xx` lower-case) with everything else literal UTF-8; integers in plain decimal (no `+`, no leading zeros, no `-0`).
3. The signature input is `TAG 0x00 canonical_body`, where TAG is an ASCII string naming the document type:

| Document | TAG |
|---|---|
| manifest | `NDM-MANIFEST-V1` |
| key list (an earlier design; **reserved, nothing is signed with it now**) | `NDM-KEYLIST-V1` |
| key-rotation statement | `NDM-KEYROTATION-V1` |

The tag stops a signature over one kind of document from being replayed as another. The same input is signed by both algorithms (ML-DSA is used in its plain, empty-context mode).

The verifier canonicalises the **parsed value** of `body` itself, verifies the signatures over those bytes, and then deserialises the typed structure **from those same canonical bytes**, so what was verified is exactly what is interpreted. Unknown fields are signed but ignored (forward compatibility). The whole file is limited to 1 MiB before parsing.

## Manifest

```json
{
  "body": {
    "schema": "ndm-manifest/1",
    "publisher": { "name": "Example Org", "domain": "example.org" },
    "serial": 7,
    "issued_at": 1767225600,
    "expires_at": 1769817600,
    "files": [
      { "path": "/releases/tool-1.2.tar.zst", "size": 1234567,
        "sha256": "…64 hex…", "blake3": "…64 hex…" },
      { "url": "https://downloads.example.org/iso/os.iso", "size": 4000000000,
        "sha256": "…", "blake3": "…",
        "mirrors": ["https://mirror.example.net/os.iso"] }
    ]
  },
  "signatures": [
    { "alg": "ed25519",   "key_id": "k1-…", "sig": "…" },
    { "alg": "ml-dsa-65", "key_id": "k1-…", "sig": "…" }
  ],
  "key": { "key_id": "k1-…", "ed25519": "…", "ml_dsa_65": "…" },
  "rotation": null
}
```

- `key` is the public half of the signing key (what `ndm-pubtool pubkey` prints). It is not part of the signed body: its id is derived from its bytes, so a different key cannot pass for it, and both signatures must verify under it. The two signatures must name that key's id.
- `publisher.domain` must equal the site the manifest was fetched from: `host`, or `host:port` for a non-default port. `publisher.id` (from an earlier design) and `publisher.name` are informational; NDM shows neither.
- A file names its location with **`path`** (an absolute URL path on the same site) and/or **`url`** (an absolute `https` URL); at least one is required. Optional `mirrors` are more absolute `https` URLs. `size`, `sha256` and `blake3` are required: BLAKE3 is NDM's content address in its cache, and SHA-256 is what sites already print.
- `serial` increases with every manifest the site issues. `expires_at - issued_at` must be at most 400 days; a verifier rejects an expired manifest and one issued in the future (5 minutes of clock skew allowed). Renewing before it expires is the site's job; NDM renews nothing.
- The `files` list is capped at 100 000 entries and the file at 1 MiB.

### Matching a download

The manifest is fetched from the **requested URL's host**. The finished file is compared with it by size and both digests:

1. Some entry has the same size, SHA-256 and BLAKE3: **match** (`site_signed`), whatever URL the bytes came from (they are the site's bytes).
2. Otherwise some entry lists the requested or final URL (`path` on the site the manifest came from, `url`, or a mirror) but its size or a digest differs: **mismatch**. This needs positive identification: the site says this URL holds something else.
3. Otherwise: nothing is claimed (a valid manifest that doesn't mention the file). Extra files on a site never get the mismatch warning.

## Key rotation

A site that wants a new key signs a **rotation statement** with the key NDM has already seen for it:

```json
"rotation": {
  "statement": { "schema": "ndm-key-rotation/1", "domain": "example.org",
                 "old_key_id": "k1-…",
                 "new_key": { "key_id": "k1-…", "ed25519": "…", "ml_dsa_65": "…" },
                 "issued_at": 1767225600, "expires_at": 1769817600 },
  "signatures": [ { "alg": "ed25519",   "key_id": "<old key id>", "sig": "…" },
                  { "alg": "ml-dsa-65", "key_id": "<old key id>", "sig": "…" } ]
}
```

The statement is canonicalised and signed like any body (tag `NDM-KEYROTATION-V1`, both algorithms, by the **old** key). A manifest signed by the **new** key and carrying this statement is accepted when the old key is the one NDM has pinned for the domain, the domain matches, the statement has not expired (at most 400 days), and the new key's id matches its bytes; NDM then pins the new key in place of the old. Rotation is one step deep: a statement signed by a key that is not pinned is not a handover. Without a valid statement a new key is reported to the person and not trusted (see file-checks.md). Publish the manifest with the statement until clients have had time to see it; after NDM has seen the new key, the statement is no longer needed.

## Publishing with `ndm-pubtool`

`keygen`, `pubkey`, `sign-manifest` (`--rotation` to embed a statement), `sign-rotation` and `verify-manifest` (checks a manifest the way NDM does; `--pinned` simulates an existing pin). Private key files hold two seeds, are written with mode 0600 and must stay off the web server. Nothing is registered with NDM.
