# A torrent on all of a person's devices

Built 2026-12-24. "All devices" for a torrent: the person's other devices fetch parts of it and
hand them over, and only the asking device keeps the files. Code:
`ndm_engine::engine::torrent_together` (when), `ndm-together` (`torrent`, `torrent_helper`,
`tunnel`). Files from websites are shared differently: [cooperative-download.md](cooperative-download.md).

## How

1. **The torrent starts here as always** and is never added again for help. Once it has a piece
   (two librqbit 9.1 peers that both start empty never tell each other what they get), the engine
   hands it to `Together::torrent`.
2. **The others are asked** (channel `swarm/1/torrent-ask`) and get the `.torrent` file, the
   wanted files, the peers the job was given, up to 50 it is connected to (a helper that has to
   find peers first may need half a minute) and its download limit.
3. **A helper runs the torrent in a session of its own**, in `together/torrents` in the cache
   directory, with its own port, its own upload limit and its own DHT and tracker setting. It
   connects to the asking torrent as an ordinary peer: a port on 127.0.0.1 whose one connection
   at a time is carried over a mesh channel (`swarm/1/torrent-peer`) to the asking torrent's own
   port. So it is encrypted, works wherever the devices reach each other, and nothing is announced
   on the Wi-Fi. Only the helper dials.
4. **Different pieces.** The helper gets a part: a range of bytes over the wanted files, end to
   end, and is told what of it the asking device has already. It selects only the files the part
   touches and keeps up to eight readers in it, 32 MiB apart (how far librqbit looks ahead), so
   librqbit fetches that first. Once all of it is there it slows down to 256 KiB/s until the
   next part comes. The asking device never lets a helper fetch from it ("unchoke" is taken out
   of what it says, `tunnel::Mute`): librqbit asks each peer for something it does not have, and
   that would be a copy of all the asking device has. The missing bytes are shared out
   evenly, the asking device taking the front. When a part is at the asking device, its helper
   gets the back half of the largest gap. When no gap of 4 MiB is left, it is let go.
5. **It must be of use.** After 3 s the asking device knows its own speed. A helper is
   judged 30 s after its first data came, or 90 s after it joined if none did: if all together are not 10% faster, they leave; one that brings less than 10% leaves.
   A device on a line that is already in use is not used, as for website files
   ([how it is found out](cooperative-download.md)); lines can be given names in the settings.
   Tried on 2026-12-24 with a public torrent (22 GiB, 4 MiB pieces), a computer and a phone in
   one home, three rounds of a minute: alone 8.6, 6.9 and 9.3 MB/s, with the phone 2.3, 7.9 and
   8.8 MB/s, though the phone brought up to 5 MiB/s of it.
6. **Then everything is deleted** on the helper: when it is let go or the download ends, when the
   connection to the asking device breaks (one that comes back asks afresh), and at the next
   start after a crash.

## Rules

- Only paired devices with at least the role `member` are asked, and helping obeys the same
  switches as for website files (help off, metered, low on battery, at most two downloads at a
  time). Every request is in `ndm devices log`.
- The connection from a helper is taken only from a device that was asked for this torrent and
  has not been let go, and it leads to this torrent session's own port and nowhere else.
- A helper needs room for all wanted files and 1 GiB more: librqbit cannot drop pieces
  again, and takes none larger than its limit for downloads from other devices.
- A helper leaves out peers that mean "this computer".
- **Private torrents stay on one device**: their tracker accounts belong to one client. Also
  under 256 MiB left to fetch (`EngineConfig::together_torrent_min_size`): librqbit looks for
  new pieces only every 5 s. Both say so.
- Which files are selected holds for the whole download. A magnet link is shared once the asking
  device has the metadata.

## What a person sees

`resolved.together`, as for website files: `note` (why nobody helps), `devices` with `bytes` and
`speed_bps`, this one first. `parts` stays empty. A helper's bytes are what came over its
connection, a fraction of a percent more than the file data. Shares of earlier runs stay.

## Known limits

- The helper's torrent upload limit holds for all it sends, also to the asking device. With a
  low one it is of little use and is let go.
- More than one helper is not tested, nor a helper that brings something, but too little.
- A helper whose peers have nothing of its part fetches other pieces of the same files from them.
- When the faster side reaches the other's part before that is done, both fetch the same pieces
  for a while.
- A helper that was released (nothing left) is not asked again in that run, also if more files
  are selected then. Switch off and on for that.
- A connection that broke comes back when librqbit dials again, which it does with growing pauses.
- A download limit of the whole session (not of the job) is not passed on to helpers.
- Not tried: two real internet lines, IPv6 listening, a helper on Windows or macOS.

## Tests

`crates/ndm-together/tests/torrent.rs`: engines, mesh connections and torrent sessions in one
process on 127.0.0.1, a seeder with a limited upload for each device. In one run, 96 MiB with
4 MiB/s a line: alone 23.2 s, with one helper 15.2 s; 19% more than the file came from outside.

## What the test showed (2026-12-24)

`cargo run --release -p ndm-torrent --example together_proof`: 192 MB, each device with a line
of 5 MB/s of its own, one run.

| | time | fetched from outside, beyond the file |
|---|---|---|
| one device | 37.4 s | 0% |
| both start empty, helper reads its half | 31.4 s | 68% |
| helper joins after the first piece, no reader | 33.4 s | 80% |
| **helper joins after the first piece and reads its half** | **20.3 s** | **11%** |

- **The asking device must have a piece before the helper connects.** Two librqbit 9.1 peers
  that both start empty never tell each other what they get: neither sends a bitfield, and
  `should_transmit_have` takes a peer without one to have everything.
- **The helper needs its own part** (a reader there), or both fetch the same pieces.
- A `have` does not wake a waiting connection in librqbit; it looks again after 5 s. So short
  downloads gain little: leave small torrents to one device.
- The helper connects to the asking device, so the running torrent need not be added again.
- Not shown then: a real mesh channel, several files (both tested since, see above), more than
  one helper, a real swarm.

## Switching while a download runs or is paused

Asked for on 2026-12-24: "Use all my devices" and "Only this device" for a download that has
begun, in the running and the paused state, for torrents and for files from websites. Videos in
pieces stay on one device.

The switch: `PUT /jobs/{id}/helpers` (`ndm_proto::SetHelpers`), `Client::set_helpers`,
`JobService::set_helpers`, `Engine::set_helpers`; stored as `Policy::together`.

- **Paused** (also waiting, failed): only stored. The devices are asked when it goes on.
- **Running:** it changes over at once, keeps what it has, and nothing is fetched twice for it.
  It never shows as paused or failed on the way.
- **Off again:** helpers are let go, the download goes on alone.
- If it cannot be (small file, login, speed limit, no versions from the server, no device),
  the download goes on alone and says why, in `resolved.together.note`, as today.
- Twice the same choice changes nothing.

## Tried between two computers (2026-12-24)

One 400 MB file, two real daemons on two computers in the same home, each held to 6 MB/s by the test server; optimised build, one run each. The switch came after about 50 MB. The file was the same each time.

| | Only this device | Switched on while running | Switched on while paused |
|---|---|---|---|
| Torrent (256 KiB pieces) | 67.0 s | 42.0 s, 4% fetched twice | 44.8 s, 1% |
| Website file | 66.9 s | 45.9 s, 18% | 46.0 s, 18% |

The website times with the switch are from an unoptimised build. With 16 KiB pieces (24,000 of them) and an unoptimised build, the same torrent took 141 s alone and 138 to 145 s with help: this computer, not the line, was the limit then.
