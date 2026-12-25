# Downloading with all your devices

Several of a person's devices fetch one file together, each over its own internet connection (architecture §7.3, product §4.4 M3).

```bash
ndm get URL --all-devices            # every device that is on and willing helps
ndm get URL --with phone,office      # only these
ndm status ID                        # who fetched what, or why nobody helped
ndm devices settings --assist off    # never help others from this device
```

The devices must be paired (`ndm devices`, [mesh.md](mesh.md)). The file ends up on the device that asked.

Code: `crates/ndm-swarm` (sharing a file, knows nothing of NDM), `crates/ndm-together` (connects it to the engine and the mesh), `ndm_engine::together` (the place in the engine). **Not tried yet:** two real computers, two real internet lines, Wi-Fi, a relay, Windows, macOS, Android.

## What happens

1. The download starts at once on this device, with the usual number of connections. The other devices are asked meanwhile.
2. After 3 seconds this device knows its own speed. Devices that said yes and are on another internet line join.
3. After 12 seconds, or 16 pieces on slow lines, they are judged. If all together are not at least 10% faster than this device alone, they leave. A device that brings less than 10% of what arrives leaves too.
4. When nobody helps (any more), the ordinary engine goes on with what is there. Nothing is fetched twice for that.

So other devices can make a download faster but not take it away: if all of them vanish, it goes on.

It is an ordinary download in every other way: list, progress, pause, resume, cancel, a restart of the daemon, checksums, the final name.

## Changing it for a download that has begun

Whether other devices may help can be changed while a download runs, waits, is paused or has failed. Asking again with `ndm get URL --all-devices` does not change it.

```bash
ndm helpers ID --all                 # every device that is on and willing
ndm helpers ID --with phone,office   # only these
ndm helpers ID --none                # only this device
```

In the apps: "Use all my devices" and "Only this device" in a download's More menu (also the right-click menu), once another device is paired. The details say who may help.

- A running download changes over at once and keeps what it has. Pieces that are there in full are checked from the disk and not fetched again; pieces there only in part are. A paused, waiting or failed one only remembers the choice; the devices are asked when it goes on.
- Switched off again, the helpers are let go and the download goes on alone.
- If nobody can help, it goes on alone and says why, as below.
- Not for a finished or cancelled download, a video in pieces, or a file that is being checked or saved.
- For programs: `PUT /jobs/{id}/helpers` with `{"together": {}}`, `{"together": {"devices": ["phone"]}}` or `{}`. An agent's token may not call it.
- Torrents: see [torrent-together.md](torrent-together.md).

### Why "Only this device"

The job says why nobody helps (`ndm status`; for programs `resolved.together.note`):

| Reason | |
| --- | --- |
| all your devices share one internet line | Found out as described below |
| your other devices did not make it faster / are too slow to help | Tried, see 3. |
| helping is switched off, low on battery, on a metered connection, busy, cannot be reached, may only receive downloads | On the other devices |
| the download needs your login | Cookies, headers that may carry a login or a password in the address are never sent to other devices |
| the file is small | Below 32 MiB |
| the server cannot send parts / does not tell versions apart | No ranges, or neither `ETag` nor `Last-Modified` |
| the download has several addresses, a speed limit, or is played early | These do not go together with it |

### Which devices share a line

Found out without asking anybody on the internet:

- the same router (hardware address of the default gateway; sent as a hash that is different for each download), or
- one reaches the other at an address in its own local network, or
- both lines were given the same name: `ndm devices settings --line NAME`. This counts more than the other two, for cases NDM gets wrong.

Otherwise they are taken for different lines, and step 3 finds out. Two devices behind one mobile carrier's address count as different, and are tried.

### On the devices that help

- They help unless their owner says no: `ndm devices settings --assist off`. On a metered connection they do not, and not when low on battery: not charging and below 20 %. With `--assist always` they help then too. A device whose charge cannot be read is not taken for low. One that falls below 20 % while helping stops, and the download goes on without it.
- Both apps say on the Devices page, under the switch, why this device would not help right now.
- Only for a device of the group with the role `member` or `admin`, by a device that has one of those roles itself, and only for its own downloads. A device that is made `receive-only` while it helps, or whose asker is, stops. Every request is in `ndm devices log`.
- At most two downloads at a time; for each at most 16 pieces of 8 MiB (a request with larger pieces is refused), in `together` in the cache directory. That is removed at the end, and at the next start if the computer went down. They need 1 GiB more free space than that.
- An address that means "this computer" (`localhost`, `127.0.0.1`) is refused, as it is written: a name that only resolves to this computer, or a redirect there, is not noticed. Like any download started by another device, the address may be in the helper's home network ([mesh.md](mesh.md)).
- A device taken out of the group stops at once, when it has heard of it.

### For programs

- Request: `policy.together` in `POST /jobs`: `{}` for all devices, `{"devices": ["phone"]}` for some (names or ids; the daemon stores ids). MCP: `cooperative: true`, optionally `helpers: ["phone"]`. An agent gets only devices its limits name (`ndm agent set --device`).
- Job: `resolved.together`, also after it has finished:
  - `note`: why only this device, or absent;
  - `devices`: `id`, `name`, `this`, `bytes` (fetched from the source), `speed_bps`; this device first, empty if nobody helped;
  - `parts`: `start`, `end`, `device` (index in `devices`): the ranges other devices fetched.
- A `job_changed` event follows each change, at most every 2 seconds.

## When it helps

| Situation | Effect |
| --- | --- |
| Devices on **different internet lines** (home broadband + phone on 5G) | Their speeds add up, minus a few percent |
| Devices on the **same line** | None. One device fetches, the others stay idle. The file is fetched once |
| The other device is elsewhere and has a **slow upload** | At most its upload speed is added, usually less |
| The other device is **much slower** | Next to nothing, but it does not slow the fast one down |
| The **link works on one device only** (login, signed for an address) | None: that device fetches, others that want the file get it from there |
| **Small files** (a few pieces of 8 MiB) | Little: few pieces to share (not measured) |
| The site slows down each connection, not each address | Adds up as long as the lines have room |

An app should therefore promise nothing beforehand, and show what each device really contributes.

## Measurements

### Compared with the ordinary engine

2026-12-23, 512 MiB, median of 3 (fastest to slowest), speeds in MiB/s. "Alone" is `ndm get` without other devices on the same line.

| Situation | Alone | `--all-devices` | Gain | Sent by the source |
| --- | --- | --- | --- | --- |
| Two lines, 20 and 20 | 26.4 s (26.1-26.4) | **16.2 s** (15.7-16.5) | 1.63x | 105% |
| Two lines, 20 and 10 | 26.2 s (26.1-26.5) | **19.1 s** (19.1-19.1) | 1.37x | 100% |
| Three lines of 20 | 26.1 s (26.1-26.1) | **12.7 s** (12.6-12.7) | 2.06x | 110% |
| Two lines, 20 and 1 | 26.1 s (26.1-26.2) | 26.3 s (26.3-26.3) | 0.99x | 102% |
| One line of 20 for both, not known beforehand | 26.1 s (26.1-26.1) | 27.3 s (27.3-27.3) | **0.96x** | 104% |
| Two lines of 40, a server that gives each connection 2 | 36.5 s (36.5-36.5) | 27.7 s (27.6-27.8) | 1.32x | 102% |
| 64 MiB, two lines of 20 | 3.4 s (3.4-3.4) | 3.5 s (3.5-3.5) | 0.98x | 100% |

With 1 GiB the first and the third gain more, since the first seconds alone count less: 52.1 s to 29.2 s (1.78x), and 52.6 s to 21.4 s (2.46x).

- **Trying costs about a second** when the devices turn out to share a line and nothing showed it before. It does not grow with the file. When NDM sees that they share one (the usual case at home), nobody is asked to join.
- **What this is:** real engines, databases, files (RAM disk) and encrypted mesh connections, in one process on one computer. Simulated are the lines: the test server sends to each device at a fixed speed. Real lines vary, and Wi-Fi between the devices can be the limit.
- With three `ndm` daemons (test build), each behind a proxy with 8 MiB/s: 200 MiB in 12.1 s and 12.3 s instead of 25.4 s.

To repeat: `TMPDIR=/dev/shm cargo run --release -p ndm-together --example together_bench`.

### Of the sharing alone

Earlier numbers for `ndm-swarm` by itself, without mesh and engine:

2026-12-23, 512 MiB, median of 5 (fastest to slowest), speeds in MiB/s:

| Devices | Best one alone | Together | Gain | Sum of the lines | Sent by the source |
| --- | --- | --- | --- | --- | --- |
| Two lines: PC 40, phone 20 | 13.2 s (13.2-13.4) | **9.2 s** (9.2-9.2) | 1.44x | 1.50x | 103% |
| Two lines of 40 | 13.2 s (13.2-13.4) | **7.1 s** (7.0-7.1) | 1.88x | 2.00x | 100% |
| Three lines: 40, 20, 10 | 13.2 s (13.2-13.3) | **8.2 s** (8.0-8.2) | 1.62x | 1.75x | 103% |
| **Same line** of 40, two devices | 13.2 s (13.2-13.3) | 13.2 s (13.2-13.4) | 1.00x | 1.00x | 100% |
| **Same line** of 40, three devices | 13.2 s (13.2-13.2) | 13.2 s (13.1-13.2) | 1.00x | 1.00x | 100% |
| Helper elsewhere: 40 and 40, but it uploads only 5 | 13.2 s (13.1-13.3) | 12.2 s (12.1-12.3) | 1.08x | 2.00x | 110% |
| Much slower helper: 40 and 2 | 13.2 s (13.2-13.3) | 13.2 s (13.2-13.3) | 1.00x | 1.05x | 105% |

NDM's ordinary engine needs 13.0 s alone on the line of 40.

- **What this is:** real time, real HTTP on one computer, real files (on a RAM disk) and hashes. The lines are speed limits in the test server, the links between devices are in memory (80 MiB/s and 3 ms; for the helper elsewhere 5 MiB/s and 40 ms). It measures the decisions. It says nothing about iroh, Wi-Fi, encryption or real lines, where the gain will be smaller.
- "Alone" is this code with one device. That is what a gain must be measured against.
- The last two rows are the weak side: a slow helper makes the source send 5 to 10% more for little or nothing. An app should leave such devices out.

To repeat: `TMPDIR=/dev/shm cargo run --release -p ndm-swarm --example swarm_bench -- --runs 5`.

## How it works

The file is cut into **pieces** of 8 MiB. Every device keeps track of who has or fetches which piece, and decides for itself; there is no leader, so any device may disappear.

1. The device where the download starts asks the source for size and validators and signs a **manifest** with them. Files without a size, range support, or an `ETag`/`Last-Modified` are not for several devices.
2. A device **claims** a piece, fetches it from the source, hashes it, signs the hash and tells the others (`have`). The others ask for the pieces they lack, the rarest first.
3. A claim counts while it makes progress (15 s). If the device leaves, its pieces are free at once.
4. When everything is claimed (**endgame**), a free device fetches a second copy of a piece, if that saves at least a fifth of the time and half a second. The first copy to arrive wins, the other is called off.
5. A **target** (a device that should get the file) writes checked pieces to a `.part` file. A **helper** keeps them in a temporary directory until all targets have them.

**One fetcher per line.** Devices with the same public address (`LaneId`, a keyed hash of it) share a line. Of them only one fetches: a target before a helper, then the one with the higher expected speed (`Swarm::capacity`). If it gets nothing for 15 s, the next one takes over.

**A helper does not fetch more than it can deliver.** It holds at most what its upload manages in 5 s, two pieces at the start. Otherwise the end of the download would wait behind its upload.

**Meeting in the middle.** Devices start at different places in the file and continue in the middle of the largest gap. If two still claim the same piece at the same moment, both apply the same rule and one gives way.

### Trust

| Case | What happens |
| --- | --- |
| A piece does not have the hash its sender announced | The piece is dropped, the sender excluded and named in the result (`BadPiece`) |
| A device signs a hash for data the source never sent | Found when this device has fetched the same piece itself (`BadHash`; all pieces from that device are fetched again), or by the publisher's digest at the end. **Otherwise it is not found.** Without a digest a cooperative download is as trustworthy as the user's own devices |
| Two other devices sign different hashes for a piece | Nobody can tell who is right: without a digest the download ends as `Disputed` |
| Malformed or senseless messages | The sender is excluded (`Protocol`) |
| The source answers 401, 403, 404 or without ranges | That device stops fetching. It still receives and passes on. If no connected device can fetch any more, the target gives up after 30 s |
| Validators or size differ | A device that wants the file and sees it from the source itself ends the swarm and deletes its partial file; the others follow. A helper's word alone does not: it only leaves. Two versions are never mixed |

The whole-file BLAKE3 hash follows from the piece hashes. A known SHA-256 costs one more read of the finished file.

A site whose servers answer with different `ETag`s for the same file (some do, by server) looks like a changed file. The download then has to run on one device.

### Restart

A target keeps a journal beside the file (`<part>.swarm`) with the manifest and the signed hashes. After a restart it reads the recorded pieces back, hashes them, and fetches what is missing. `saved_manifest` finds the swarm to join again; another manifest starts from nothing. Helpers start empty; `remove_leftovers` clears what a killed one left.

## How it is connected

- **Links.** Two mesh channels per pair of devices, one for messages, one for file data. The device with the smaller id connects, again when the other one comes back. Every device is connected to every other.
- **Asking.** A third channel: the signed manifest, yes or no, then who takes part, then "stop". A restarted device asks again with the same manifest and goes on.
- **Identity.** `Mesh::sign` and `verify`, contexts `NDM-SWARM-MANIFEST-V1` and `NDM-SWARM-PIECE-V1`. No key leaves the mesh.
- **The source** is fetched through the engine: its connection limits, its global speed limit, its rules for redirects and TLS. This holds for helpers, too.
- **No slower than alone.** The wanting device uses the job's own number of connections. The next piece is asked for before one ends, and when no piece is left, free connections help with the last ones.

**Memory:** a piece is held in memory until its hash is checked, so the wanting device needs up to (connections + 4) times 8 MiB: 96 MiB with 8 connections. The ordinary engine needs next to nothing.

## Messages

A frame is version, kind, body; at most 1 MiB of file data. `status` (first on a link, then every 2 s), `manifest`, `bitfield`, `have`, `claim`, `request`, `piece`, `cancel`, `abort`. Lengths are checked before memory is reserved, unknown kinds and extra bytes are errors. Tests feed the decoder random and altered input.

`status` is not in the original list of §7.3. It says whether a device can fetch, its lane and speed, and whom it is connected to; without it no device could tell whose turn it is.

## Tests

- **Scheduler** (`sched/tests.rs`): random swarms of 2-5 devices that leave, stall, are refused or fall silent, with and without delay between them. In every step: no device claims a piece for which it knows a live claim, and double claims end as soon as the news has travelled. In the end every target has every piece while one device can fetch. `PROPTEST_CASES=30000 cargo test --release -p ndm-swarm --lib sched` for a longer run.
- **Swarms** (`tests/swarm.rs`): the real driver with real files in simulated time: loss, corruption, lies, 403, changed file, restart, metering, forged messages.
- **HTTP** (`tests/http.rs`): a local server in real time.
- **Together** (`crates/ndm-together/tests`): engines and mesh nodes in one process, over real encrypted connections: every reason to go on alone, a device taken out, killed, coming back, pause, restart.
- **Command line** (`crates/ndm-cli/tests/together.rs`): three daemons, each behind a proxy with a limited speed.

## Not done

- Torrents do not use this: [torrent-together.md](torrent-together.md).
- Lanes trust the public address. Phones behind one carrier's shared address (CGNAT) count as one line although each has its own radio link; devices that report IPv4 and IPv6 count as two.
- Joining a finished device as a pure seed: for that the mesh uses iroh-blobs.
- Not done with it: mirrors, a speed limit for the download, playing early.
- A device asked by a program of its own accord ("this file, for me, from all") works; a file for several devices at once does not, though `ndm-swarm` can do it.
