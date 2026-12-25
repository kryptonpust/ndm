# Engine speed: splitting, stalls, mirrors

Code: `crates/ndm-engine/src/segments.rs` (decisions, no I/O), `transfer.rs` (workers), `sources.rs` (mirrors).

## What a free connection does

In this order (`SegmentMap::claim_at`):

1. Take a segment nobody is working on.
2. Take over a segment whose connection is silent for `stall_timeout` (2 s; at least four times the server's usual response time; doubled each time in a row).
3. Split the segment that would finish last, by speed. Skipped when it is about to finish anyway, because a split costs its connection a new handshake.
4. Take over a segment too small to split when starting again is expected to be over twice as fast (at most 4 times per segment; never while a speed cap is on).
5. Otherwise wait: a connection may still stall or fail.

A silent connection also replaces itself while others receive. When all are silent the network is the problem, and the 30 s read timeout and retry budget apply as before. Time spent waiting for a speed cap is not silence.

**Failures.** The retry budget counts failures in a row during which *no* connection of the job received anything. A server that accepts two connections and refuses six no longer fails or delays the job.

## Mirrors

- `source` must answer; it is what the job is about. A mirror must report the same size, support ranges, and serve the same bytes as `source` in three samples of 64 KiB (start, middle, end).
- **Samples are not proof of the whole file.** Two builds of equal size that differ only elsewhere would pass. Give a digest (`--sha256`) when there is one: a mismatch is then re-fetched from `source` alone.
- Mirrors never get the job's cookies or headers. An `http://` mirror of an `https://` download is ignored unless a digest is given.
- A failing mirror is dropped. If `source` fails half-way, the mirrors finish the file. At most 8 mirrors are used.
- Not done: using a mirror when `source` does not answer at the start; a field for mirrors in the desktop app.

## Measurements

`cargo run --release -p ndm-engine --example bench -- --runs 5 [--compare]`: a local server that misbehaves on purpose; every file is checked by SHA-256. This times the scheduler on one computer (loopback), not an internet connection.

| Scenario | Before (median of 3) | After (median of 5) | aria2c (1 run) |
| --- | --- | --- | --- |
| 64 MB, every 4th connection 16x slower | 9.51 s | 3.24 s | 6.43 s |
| 64 MB, 2 of the first 8 connections go silent | 31.59 s | 2.89 s | 60.86 s |
| 7 MB, first of 4 connections 80x slower | 35.23 s | 1.19 s | 10.39 s |
| 32 MB, server refuses more than 2 connections | 2.98 s | 2.13 s | 2.02 s |
| 64 MB, every connection 4 MB/s | 2.17 s | 2.18 s (of 3) | 2.02 s |

## Checksums

Since 2026-12-23 SHA-256 and BLAKE3 are computed only on request (see architecture §4.3); `bench -- --hash` turns them on. 512 MB with no speed limit (median of 5, two rounds): **0.24 s** without, 0.81-0.95 s with; aria2c 0.34 s, curl 0.19 s.

Why they cost so much: the hasher follows the contiguous start of the file. With N equal parts arriving together, that is about 1/N of the file until the end, so most hashing happens *after* the last byte, at roughly 400-500 MB/s here and slower if the file is read back from disk (an estimated two minutes for 50 GB). Not done: the two digests on separate cores.

## In order

Downloads with checksums, and videos with "Play as soon as possible", are fetched in order (`SegmentMap::in_order`): each connection takes the next piece from the front, sized to last about 10 s (2 s near a player). At the end the usual splitting takes over. Everything else still starts with equal parts.

| 8 connections | Equal parts | In order |
| --- | --- | --- |
| 2 GB, 4 MB/s each, 50 ms away, no checksums | 64.3 s | 65.1 s |
| The same with checksums (2 runs) | 66.1 s, 66.5 s | 65.2 s, 65.4 s |
| 512 MB, 8 MB/s each, 100 ms away, no checksums | 8.4 s | 8.9 s |

So order costs 1% on a long download and more on a short one over a slow answer, because each piece waits for one round trip. With checksums it is repaid at the end: the wait there grows with the file, the cost of the order hardly does.
