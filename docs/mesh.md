# Your devices as one (NDM Mesh)

Computers you own can start downloads on each other, show each other's downloads, and copy finished files. They talk directly: no account, no NDM server. Code: `crates/ndm-mesh`; design: [ndm-architecture.md](ndm-architecture.md) §7.3 and §7.4.

It is **off until you pair a device**. Before that NDM opens no socket for it, announces nothing, and has no device keys.

## Use

In the desktop app: **Devices** (the box at the foot of the sidebar) lets a device in with a QR code or text, joins with a code, shows what the others download and copies finished files here; **Download on** in the add dialog starts a download elsewhere. On the command line:

On the device that is there already:

```bash
ndm devices pair --name server
```

It prints a command with a code. Run that on the new device within two minutes:

```bash
ndm devices join ndm-pair-1:... --name laptop
```

Both show six digits. If they are the same, say `y` on the first device. (`ndm devices join -` reads the code from the standard input, where other users of the computer cannot see it.)

```bash
ndm devices                                  # who is there, and on
ndm get URL --device server -o films         # download over there, into its folder `films`
ndm list --all-devices
ndm pause ID --device server                 # also resume, cancel
ndm fetch ID --from server -o ~/Videos       # copy the finished file here
ndm devices rename laptop "old laptop"
ndm devices role laptop receive-only         # admin, member, receive-only
ndm devices remove laptop                    # lost, stolen, sold: for good
ndm devices leave                            # take this device out, forget the others
ndm devices log                              # what others did, or tried to do, here
ndm devices settings --folder ~/Inbox --max-size 50G --accept on
ndm get URL --all-devices                    # download here, all devices help
```

- The device that downloads decides where files go: its folder for this (the default download folder unless set), and below it the subfolder you name.
- `ndm fetch` continues an interrupted copy when you run it again, also after either computer was restarted. The file must have the BLAKE3 checksum the other device computed, or the copy is thrown away.
- Cookies, and all headers but a few harmless ones such as `User-Agent`, are **not** sent to other devices, so private `hf://` and `gh://` downloads and `--cookie` do not work with `--device`.

| Role | May |
|---|---|
| `receive-only` | nothing on other devices; they may start downloads on it |
| `member` (default) | start, see and control downloads on the other devices, copy their files |
| `admin` | also add, rename and remove devices and change roles |

Downloading one file with several devices has its own page: [cooperative-download.md](cooperative-download.md).

**Agents** (`ndm mcp`) may use no device until you say so: `ndm agent set --device server`. The agent then has the `devices` tool and can give `device` to the other tools. It sees and controls only downloads it started there. Its site and size limits apply; its folder limits do not, since the other device chooses the folder. It cannot copy files here, pair or manage devices.

## How devices find each other

By mDNS on the local network (service `_ndm-mesh1._udp.local`), at the addresses where they last met, and at addresses other devices of the group met them. The UDP port stays the same between runs, for firewall rules. Nothing on the internet is asked: no discovery service, no DNS lookup, no relay, no port mapping on the router. So by default devices reach each other at home, or over a VPN such as WireGuard or Tailscale, not from anywhere.

`ndm devices settings --relay https://relay.example.org` (the same on all devices) adds an [iroh relay](https://github.com/n0-computer/iroh) of your choice, which then connects devices in different networks. It sees which of your devices are on, their IP addresses and how much they send, not what. Relay traffic has no cap. The connection to the relay itself also requires X25519MLKEM768; a relay without it does not work.

## Security

**On the wire.** QUIC with TLS 1.3 (iroh, rustls, aws-lc-rs). The only key exchange offered or accepted is the hybrid **X25519MLKEM768**; there is no classical fallback. iroh allows this (`Builder::crypto_provider` with one `kx_groups` entry), and the test `a_classical_only_peer_is_refused` shows both directions failing in the TLS handshake (`NoKxGroupsInCommon`), while the same endpoint with the hybrid group gets through.

**Who is who.** A device has two keys: Ed25519 (its iroh node key, proved by TLS) and ML-DSA-65. After the TLS handshake both sides sign a value only this TLS session can produce (RFC 5705 exporter) and both greetings, with both keys. A node that is not a member by its TLS key learns nothing except that NDM is there. Device ids (`d1-…`) are fingerprints of both keys.

**The group** is a log of entries, each signed with both keys of an admin, each naming the entries before it. Devices pass it on when they meet. Rules for changes made at the same time on devices that were apart:

- A removal always stands and is for good; those keys never come back.
- Names carry no weight. A device's new name for another one is forgotten when the device that gave it is removed, or loses the role admin, unless that change knew of the name (entries written now never name a rename as seen). Devices that were apart may show different names until the next rename.
- What an admin did while another admin was taking its rights away does not count, so a stolen admin device cannot answer with entries that look older. Except removals: **a stolen admin device can remove other devices, also after it was removed**, until everyone has heard. The damage is lost access, never gained access; pair again.
- A removed device is refused by each device from the moment that one hears of it, and nothing it sends is stored from then on. One that has been offline since still accepts it until it meets another device of the group.
- What a node brings that is not yet a known member (a device let in while this one was away) is stored only if it is a member with those entries, and has proved both its keys.
- The log has room for 2000 entries, not counting renames; removals are taken beyond that. Each device may give 64 names, and a device is removed at most 8 times (by admins apart from each other). Logs filled with names by an older NDM stay usable.

**Pairing.** The code has the existing device's node id, the fingerprint of both its keys, its addresses, and a random 256-bit secret, good for one device and two minutes. Both sides prove they know the secret with a MAC over the TLS session. Someone who photographs the code can use it first; then the digits on your screen are not the ones on your new device. So compare them.

**Requests.** Every request carries a value derived from the connection and a number that counts once: repeated ones, and ones recorded on another connection, are refused. Limits per device: 20 requests a second (bursts of 200), 4 connections, 4 copies and 8 event streams at a time. The role is checked for each request, and again while a file or events are being sent.

**What another device can make this one do.** Download http(s) addresses and torrents into the folder set for it, within the size limit; nothing is ever run. It cannot name a path outside, also not through links inside the folder. It can get files of finished NDM downloads, by download id, if the file is still the regular file with the size and age it had when finished. (A phone publishes a finished file as a copy with a new date: there its size is checked, and the device that fetches checks the checksum taken at download time. Without one, a change that keeps the size is not noticed.) Everything it does or is refused is written to the audit log (table `events`; `ndm devices log`), repeated reading at most once a minute; the latest 5000 lines are kept. Requests between devices about the group and about free space are not logged.

A `member` is trusted with a lot: it can have this computer fetch any address this computer can reach on its networks, also in your home network, and then get the result. Give `receive-only` to devices you trust less.

Not this computer itself: `localhost`, loopback addresses and `0.0.0.0` are refused. This looks at the address **as it is written**. A name that resolves to this computer, a redirect there, the pieces a video playlist names, the trackers of a torrent, and this computer's own address on the network are **not** checked.

**What members see.** A member sees this computer's downloads with their addresses, and addresses can carry secrets: a signed link or a token in the query is visible to every member device, and in the audit log of the device that was asked. Addresses with `user:password@` are not sent to other devices, nor taken from them. A `receive-only` device sees none of this.

**What the network sees.** While it has a paired device, NDM announces itself by mDNS on **every network this computer joins**, also a café's or a hotel's: its node id, which is the device's lasting Ed25519 key and so recognises it from one network to the next, its local addresses and its port. Nothing else is said, and only members get further, but others there can tell that this computer runs NDM and that it is the same one as before.

**Helping with a download** (`--all-devices`) makes a device fetch parts of an address another member names, and send them there. It keeps them in a directory of its own for as long as they are needed, never where files are saved. Settings for it: `ndm devices settings --assist on|off|always`; refusals and help given are in the log.

**Keys** are in `mesh-identity.json` beside the token file, readable only by you (`0600`; on Windows as your profile folder is). They are **not** protected by a TPM, Secure Enclave or password.

Every key, signature, message and the pairing code carries a version, and keys and signatures the names of their algorithms.

## Not done yet

- Reaching devices from other networks without a VPN or your own relay (no NDM relay, no discovery outside the LAN).
- Typing a short code instead of the long one (needs a PAKE such as CPace and a maintained library). The desktop app draws the code as a QR code; `ndm` on the command line does not.
- Sending logins along; schedules and conditions for downloads on other devices; torrents with several files with `ndm fetch`; moving a download to another device; deleting one there.
- Queueing for a device that is off ("send to my phone").
- Notifying the person at the other device: a new download just appears in its list.
- Hardware-protected keys. An outside security review of pairing and group log, which the plan asks for before release.
- Settings sync.

## For protocols on top

`Mesh::register_channel(name, handler)` and `Mesh::open_channel(device, name)` give a two-way stream of messages (up to 16 MiB) between two members, already authenticated and encrypted as above; see the docs of `ndm_mesh::Channel`. `Mesh::members`, `is_connected` and `subscribe` say who is there. `Mesh::sign` / `verify` make short-lived Ed25519 signatures (piece hashes) under a context of your own. In the daemon: `RunningDaemon::mesh()`.

Unlike the design, copying uses a small ranged protocol instead of iroh-blobs: iroh-blobs wants to own the files in a store of its own and to know their BLAKE3 beforehand, while NDM's files stay where the person put them and usually have no checksum. The cost: damage is found at the end of the file, not per chunk, and then the whole file is copied again (once).
