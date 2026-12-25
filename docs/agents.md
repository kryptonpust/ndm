# NDM for AI agents

`ndm mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server over stdin/stdout. The agent starts it; it starts the NDM daemon when needed. Downloads belong to the daemon and go on when the agent ends.

## Setup

```bash
claude mcp add ndm -- ndm mcp
```

Other clients (Claude Desktop, Cursor, VS Code, ...) take the same command: `"command": "ndm", "args": ["mcp"]`. Give credentials, if needed, in the server's environment: `HF_TOKEN`, `GITHUB_TOKEN`.

Suggested line for `CLAUDE.md` / `AGENTS.md`: *Use the `ndm` tools for downloads over 100 MB and for anything from Hugging Face or GitHub releases.*

## Tools

| Tool | What it does |
|---|---|
| `download` | Starts (or finds) a download and waits up to 20 s for it. `source`, `directory` (absolute), optional `include`, `exclude`, `sha256`, `checksums`, `wait_seconds`. A video in pieces (`.m3u8`, `.mpd`) is saved as one file; `height` picks its size (else the best up to 1080p) |
| `list_files` | Files and sizes of an `hf://` or `gh://` address, without downloading |
| `wait` | Blocks until done or a timeout (50 s by default) |
| `status`, `list` | State now; recent downloads |
| `pause`, `resume`, `cancel` | Control. `cancel` discards unfinished data, never a finished file |
| `verify` | SHA-256 and BLAKE3 of a local file, compared with an expected one |
| `limits` | What the person allows this agent |
| `devices` | The person's other devices this agent may use, whether they are on, free space |

`download`, `wait`, `status`, `list`, `pause`, `resume` and `cancel` take an optional `device`: the download then runs, and stays, on that device ([mesh.md](mesh.md)).

Checksums are **on** for agent downloads (off for people, architecture §4.3): that is what fills the cache, so a second project asking for the same model copies it instead of downloading. On filesystems without reflinks (ext4, NTFS) the cache copy takes as much disk space again; `ndm cache gc --max-size` trims it (stop the daemon first: `ndm daemon stop`), and `checksums: false` skips it.

## Limits

`ndm mcp` acts as an *agent*: a name with its own token and limits. Without `--agent NAME` that is `default`, made when first needed and may save **only into the download folder** (the one in the settings, else the system's), from any site and at any size. Agents made before keep the limits they had.

```bash
ndm agent set --folder ~/models --site huggingface.co --max-size 50G
```

```bash
ndm agent set ci --folder /srv/artifacts --site "*.example.org"
```

`ndm mcp --agent ci` then acts as `ci`; an agent nobody has set up is refused. `--folder` and `--site` replace the list; `--add-folder` and `--add-site` add to it. A refusal names the command that would allow it, for the user to run. `ndm agent list` shows them, `ndm agent remove NAME` takes the access away, `default` included: it is not made again by itself until `ndm agent set` brings it back (with the download folder again). Changes apply from the next request on, also to a running agent; downloads already running go on.

An agent you make with `ndm agent set NAME` has only the limits you give it. `--any-folder`, `--any-site` and `--any-size` lift one.

**Hidden and program folders.** Whatever the limits, no agent may save into a hidden folder under your home folder (`~/.config`, `~/.ssh`, `~/.local/bin`, ...), into `~/bin`, into autostart or shell profile folders (`~/Library` on macOS, `AppData` and the PowerShell folders on Windows), or into Python's `site-packages`, unless its folders name that place or one inside it. The refusal gives the command; for an agent that may save anywhere it is `ndm agent set --folder / --folder ~/.config/app`, which keeps everything else. A torrent brings folders of its own, so an agent may not save one into the home folder itself or above it.

Other devices are different: an agent may use **none** until `ndm agent set --device NAME` (`--add-device`, `--no-device`). There the agent's sites and size apply, not its folders: the other device chooses the folder.

The daemon enforces this for the token, whatever program presents it:

- **Always**, with or without limits: an agent sees only downloads it asked for and controls only those it started. It cannot delete downloads or files, replace an existing file (it names a folder, never a file), change anything about a download it did not start (asking for a person's download again neither adds files to it nor changes its schedule), change settings or limits, read the event stream, or accept a site's new signing key. Endpoints are closed to agents unless listed in `agent::need`; a test tries every one in the API.
- **Folders**: symbolic links are resolved, `..` is refused.
- **Sites**: the address asked for and all mirrors. With a site list torrents are refused.
- **Size**: per download, also for servers that announce no size and for torrents, and for files added to the agent's own torrent. A limit lowered later holds on resume. On another device, where it cannot be lowered, a download is resumed only if it is known to fit or was started with a limit no higher.

What this does **not** stop:

- An agent that can run shell commands can use `curl`, or `ndm get`, which acts as you. The limits are for agents that only have NDM's tools, and against mistakes. They are not a sandbox.
- An allowed site may redirect elsewhere (Hugging Face and GitHub do, to their file servers), and NDM follows. The site list says whom you trust to name the file, not every server involved.
- `hf://` and `gh://` listings are fetched by `ndm mcp` itself, also when the site is not allowed; the download is then refused.
- There is no limit on the number of downloads or the total size.
- The folder rules look at the folder asked for when the download is added or resumed, not at links made in it later.
- On another device, an agent's `download` of a torrent already there is handled as that device's own request: the rule about files of a download it did not start is not applied there.

## Addresses (also for `ndm get`)

```text
hf://ORG/NAME[@REVISION][/PATH]     hf://datasets/ORG/NAME   hf://spaces/ORG/NAME
gh://OWNER/REPO[@TAG][/ASSET]       ASSET may be a pattern: *linux*x86_64*
```

A `/` in a revision or tag is written `%2F`. Crate `ndm-sources` expands an address before anything is submitted: the revision becomes its commit, each file an ordinary HTTPS job with the SHA-256 the site publishes (Hugging Face: LFS files; GitHub: assets with a digest). Small Hugging Face files have no SHA-256; for them NDM compares the Git file id the site lists (SHA-1 based: good against damage, not against a determined forger). `verified` is true either way. File names from the site are refused unless they are plain relative names.

**Tokens** are read from the environment only, never from other programs' files. The Hugging Face token is used only when something is private or gated. The GitHub token is used for every API request (anonymous use is limited to 60 an hour) and goes with a download only from a private repository. A token that goes with a download is stored with the job in NDM's database, in plain text, like other request headers.

**Expiring links.** Both sites redirect to signed links that live about an hour. When one stops working the engine asks the original address for a new one and carries on, if size and ETag still match.

## Not done yet

- Limits in the desktop app (only `ndm agent` for now); totals per day.
- `s3://`, `gs://`, `az://`; `cache_lookup`; receipts as MCP resources; Streamable HTTP; progress notifications.
- At most 200 files per `download` call (5000 with `ndm get`).
