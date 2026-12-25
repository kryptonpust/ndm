//! Frontier hasher: SHA-256 and BLAKE3 over the contiguous written prefix of
//! the file (architecture §4.3), with checkpointable state.
//!
//! Segments finish out of order and splits make boundaries arbitrary, so
//! per-segment hashes cannot be combined. Instead the hasher follows the
//! *frontier* — everything before the first unfinished byte — and reads the
//! bytes back from the file, so hashing overlaps the download.
//!
//! # Checkpointing (why a resume does not re-read the finished prefix)
//!
//! The input is cut into fixed, aligned *blocks* (1 MiB by default).
//!
//! - **SHA-256**: `sha2` 0.11 implements `SerializableState`, so the midstate
//!   (8 words + length; the buffer is empty at a block boundary) is exported
//!   and restored directly.
//! - **BLAKE3**: its incremental state cannot be exported, but its tree can.
//!   Each completed block is hashed as an aligned subtree
//!   (`hazmat::set_input_offset` + `finalize_non_root`) and merged into a
//!   binary-counter *stack* of chaining values (at most one per set bit of the
//!   block count: ≤ 64 × 32 bytes). The stack is the whole state. At the end
//!   the right edge is folded and the last merge is the root, which yields
//!   exactly `blake3::hash` of the file (verified against it in tests).
//!
//! A checkpoint is taken whenever a block closes, so `offset` is always a
//! multiple of the block size. The engine persists the latest one together
//! with the segment checkpoint, in one transaction, using only an offset that
//! is at or below the frontier it also persists.

use std::fs::File;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use blake3::hazmat::{HasherExt, Mode, merge_subtrees_non_root, merge_subtrees_root};
use sha2::digest::common::hazmat::SerializableState;
use sha2::{Digest as _, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio_util::sync::CancellationToken;

use crate::fileio::read_exact_at;
use crate::segments::SegmentMap;

/// Hex digests of a complete file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Digests {
    /// SHA-256, lower-case hex.
    pub sha256: String,
    /// BLAKE3, lower-case hex.
    pub blake3: String,
}

/// Incremental dual hasher.
pub struct DualHasher {
    sha: Sha256,
    b3: blake3::Hasher,
    hashed: u64,
}

impl Default for DualHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl DualHasher {
    /// A fresh hasher at offset 0.
    pub fn new() -> Self {
        Self {
            sha: Sha256::new(),
            b3: blake3::Hasher::new(),
            hashed: 0,
        }
    }

    /// Feed the next bytes of the stream.
    pub fn update(&mut self, bytes: &[u8]) {
        self.sha.update(bytes);
        self.b3.update(bytes);
        self.hashed += bytes.len() as u64;
    }

    /// Bytes consumed so far.
    pub fn hashed(&self) -> u64 {
        self.hashed
    }

    /// Finish and return the digests.
    pub fn finish(self) -> Digests {
        Digests {
            sha256: hex::encode(self.sha.finalize()),
            blake3: self.b3.finalize().to_hex().to_string(),
        }
    }
}

/// Default checkpoint granularity.
pub const DEFAULT_BLOCK: u64 = 1 << 20;

const CKPT_VERSION: u8 = 1;

/// Serialisable hasher state at a block boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashCheckpoint {
    /// Bytes covered (a multiple of `block`).
    pub offset: u64,
    /// Block size the state was built with.
    pub block: u64,
    sha_state: Vec<u8>,
    stack: Vec<[u8; 32]>,
}

impl HashCheckpoint {
    /// Encode as `[version][block u64][offset u64][sha len u16][sha][n u8][n × 32]`.
    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(20 + self.sha_state.len() + 32 * self.stack.len());
        v.push(CKPT_VERSION);
        v.extend_from_slice(&self.block.to_le_bytes());
        v.extend_from_slice(&self.offset.to_le_bytes());
        v.extend_from_slice(
            &u16::try_from(self.sha_state.len())
                .unwrap_or(0)
                .to_le_bytes(),
        );
        v.extend_from_slice(&self.sha_state);
        v.push(u8::try_from(self.stack.len()).unwrap_or(0));
        for cv in &self.stack {
            v.extend_from_slice(cv);
        }
        v
    }

    /// Decode; `None` for anything malformed or from another version.
    pub fn decode(b: &[u8]) -> Option<Self> {
        let (&ver, b) = b.split_first()?;
        if ver != CKPT_VERSION {
            return None;
        }
        let block = u64::from_le_bytes(b.get(..8)?.try_into().ok()?);
        let offset = u64::from_le_bytes(b.get(8..16)?.try_into().ok()?);
        let sha_len = usize::from(u16::from_le_bytes(b.get(16..18)?.try_into().ok()?));
        let sha_state = b.get(18..18 + sha_len)?.to_vec();
        let rest = b.get(18 + sha_len..)?;
        let (&n, rest) = rest.split_first()?;
        if rest.len() != usize::from(n) * 32 {
            return None;
        }
        let stack = rest.as_chunks::<32>().0.to_vec();
        Some(Self {
            offset,
            block,
            sha_state,
            stack,
        })
    }
}

/// Dual hasher whose state can be checkpointed at block boundaries. Produces
/// the same digests as hashing the whole stream at once.
pub struct BlockHasher {
    block: u64,
    sha: Sha256,
    /// The block being filled, hashed as an aligned subtree.
    cur: blake3::Hasher,
    cur_len: u64,
    closed: u64,
    stack: Vec<[u8; 32]>,
    latest: Option<HashCheckpoint>,
}

impl Default for BlockHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl BlockHasher {
    /// A fresh hasher with the default block size.
    pub fn new() -> Self {
        Self::with_block(DEFAULT_BLOCK)
    }

    /// A fresh hasher; `block` must be a power of two and a multiple of 1024.
    pub fn with_block(block: u64) -> Self {
        assert!(
            block.is_power_of_two() && block >= blake3::CHUNK_LEN as u64,
            "block must be a power of two >= {}",
            blake3::CHUNK_LEN
        );
        Self {
            block,
            sha: Sha256::new(),
            cur: blake3::Hasher::new(),
            cur_len: 0,
            closed: 0,
            stack: Vec::new(),
            latest: None,
        }
    }

    /// Continue from a checkpoint; `None` if it is malformed, was made with
    /// another block size, or does not fit `block`.
    pub fn from_checkpoint(c: &HashCheckpoint, block: u64) -> Option<Self> {
        if c.block != block
            || c.offset == 0
            || !c.offset.is_multiple_of(block)
            || c.stack.len() != (c.offset / block).count_ones() as usize
        {
            return None;
        }
        let mut sha_bytes = sha2::digest::common::hazmat::SerializedState::<Sha256>::default();
        if sha_bytes.len() != c.sha_state.len() {
            return None;
        }
        sha_bytes.copy_from_slice(&c.sha_state);
        let sha = Sha256::deserialize(&sha_bytes).ok()?;
        let closed = c.offset / block;
        let mut cur = blake3::Hasher::new();
        cur.set_input_offset(c.offset);
        Some(Self {
            block,
            sha,
            cur,
            cur_len: 0,
            closed,
            stack: c.stack.clone(),
            latest: Some(c.clone()),
        })
    }

    /// Bytes consumed so far (including any restored prefix).
    pub fn hashed(&self) -> u64 {
        self.closed * self.block + self.cur_len
    }

    /// The most recent checkpoint (set whenever a block closes).
    pub fn checkpoint(&self) -> Option<&HashCheckpoint> {
        self.latest.as_ref()
    }

    /// Feed the next bytes of the stream.
    pub fn update(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            // A full block is closed lazily, only once more data follows: if
            // it turns out to be the last one it needs *root* finalisation.
            if self.cur_len == self.block {
                self.close_block();
            }
            let room = usize::try_from(self.block - self.cur_len).unwrap_or(usize::MAX);
            let (now, rest) = bytes.split_at(room.min(bytes.len()));
            self.sha.update(now);
            self.cur.update(now);
            self.cur_len += now.len() as u64;
            bytes = rest;
        }
    }

    fn close_block(&mut self) {
        let mut cv = self.cur.finalize_non_root();
        self.closed += 1;
        let mut n = self.closed;
        while n & 1 == 0 {
            if let Some(left) = self.stack.pop() {
                cv = merge_subtrees_non_root(&left, &cv, Mode::Hash);
            }
            n >>= 1;
        }
        self.stack.push(cv);
        let mut fresh = blake3::Hasher::new();
        fresh.set_input_offset(self.closed * self.block);
        self.cur = fresh;
        self.cur_len = 0;
        self.latest = Some(HashCheckpoint {
            offset: self.closed * self.block,
            block: self.block,
            sha_state: self.sha.serialize().to_vec(),
            stack: self.stack.clone(),
        });
    }

    /// Finish. `None` only for a state that cannot arise from `update`
    /// (a restored checkpoint with no further input).
    pub fn finish(mut self) -> Option<Digests> {
        let sha256 = hex::encode(self.sha.finalize_reset());
        let blake3 = if self.closed == 0 {
            // At most one block: the plain hasher *is* the root.
            self.cur.finalize().to_hex().to_string()
        } else {
            if self.cur_len == 0 {
                return None;
            }
            let mut cv = self.cur.finalize_non_root();
            while self.stack.len() > 1 {
                let left = self.stack.pop()?;
                cv = merge_subtrees_non_root(&left, &cv, Mode::Hash);
            }
            merge_subtrees_root(self.stack.first()?, &cv, Mode::Hash)
                .to_hex()
                .to_string()
        };
        Some(Digests { sha256, blake3 })
    }
}

const READ_CHUNK: u64 = 1 << 20;

/// What the frontier hasher shares with the checkpointing code.
#[derive(Clone, Default)]
pub struct HashShare {
    /// Latest checkpoint, published whenever a block closes.
    pub latest: Arc<Mutex<Option<HashCheckpoint>>>,
    /// Bytes read back from the file by the hasher (prefix skipped on resume is not counted).
    pub read_bytes: Arc<AtomicU64>,
}

/// How [`follow_frontier`] starts and reports.
pub struct FollowOpts {
    /// Block size (checkpoint granularity).
    pub block: u64,
    /// Checkpoint to continue from (validated by the caller against the frontier).
    pub resume: Option<HashCheckpoint>,
    /// Shared outputs.
    pub share: HashShare,
    /// Poll interval while waiting for the frontier to advance.
    pub poll: Duration,
}

/// Follow the write frontier of `map` and hash the file as it grows.
/// Returns `None` if cancelled before the whole file was hashed.
pub async fn follow_frontier(
    file: Arc<File>,
    map: Arc<Mutex<SegmentMap>>,
    total: u64,
    opts: FollowOpts,
    cancel: CancellationToken,
) -> Result<Option<Digests>, std::io::Error> {
    let FollowOpts {
        block,
        resume,
        share,
        poll,
    } = opts;
    let mut hasher = resume
        .as_ref()
        .and_then(|c| BlockHasher::from_checkpoint(c, block))
        .unwrap_or_else(|| BlockHasher::with_block(block));
    loop {
        let frontier = map.lock().map_or(0, |m| m.frontier());
        let hashed = hasher.hashed();
        if hashed >= total {
            return hasher
                .finish()
                .map(Some)
                .ok_or_else(|| std::io::Error::other("hasher state inconsistent"));
        }
        if hashed < frontier {
            let len = usize::try_from((frontier - hashed).min(READ_CHUNK)).unwrap_or(1 << 20);
            let f = Arc::clone(&file);
            hasher = tokio::task::spawn_blocking(move || {
                let mut buf = vec![0u8; len];
                read_exact_at(&f, &mut buf, hashed)?;
                hasher.update(&buf);
                Ok::<_, std::io::Error>(hasher)
            })
            .await
            .map_err(std::io::Error::other)??;
            share.read_bytes.fetch_add(len as u64, Ordering::Relaxed);
            if let (Some(c), Ok(mut slot)) = (hasher.checkpoint(), share.latest.lock())
                && slot.as_ref().is_none_or(|old| old.offset < c.offset)
            {
                *slot = Some(c.clone());
            }
            continue;
        }
        tokio::select! {
            () = cancel.cancelled() => return Ok(None),
            () = tokio::time::sleep(poll) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        let mut h = DualHasher::new();
        h.update(b"ab");
        h.update(b"c");
        let d = h.finish();
        assert_eq!(
            d.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(d.blake3, blake3::hash(b"abc").to_hex().to_string());
    }

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i.wrapping_mul(31) % 251) as u8).collect()
    }

    fn expect(d: &[u8]) -> Digests {
        let mut h = DualHasher::new();
        h.update(d);
        h.finish()
    }

    /// Same digests as hashing in one go, for every size around the block
    /// boundaries (power-of-two and not) and awkward update sizes.
    #[test]
    fn block_hasher_matches_blake3_and_sha256() {
        let block = 4096u64;
        let sizes = [
            0usize, 1, 1023, 1024, 4095, 4096, 4097, 8191, 8192, 8193, 12_288, 12_289, 16_384,
            20_480, 28_672, 40_000, 65_536, 65_537, 100_000, 131_072,
        ];
        for &n in &sizes {
            let d = data(n);
            let want = expect(&d);
            assert_eq!(want.blake3, blake3::hash(&d).to_hex().to_string());
            for step in [1usize, 7, 1000, 4096, 5000, usize::MAX] {
                let mut h = BlockHasher::with_block(block);
                let mut rest = &d[..];
                while !rest.is_empty() {
                    let (a, b) = rest.split_at(step.min(rest.len()));
                    h.update(a);
                    rest = b;
                }
                assert_eq!(h.hashed(), n as u64);
                assert_eq!(h.finish().expect("digests"), want, "size {n} step {step}");
            }
        }
    }

    /// Resuming from *every* checkpoint yields the same digests, and the
    /// encode/decode round trip is lossless.
    #[test]
    fn resume_from_every_checkpoint_gives_the_same_digests() {
        let block = 2048u64;
        for n in [2049usize, 4097, 6144, 6145, 10_000, 16_385, 33_333, 70_000] {
            let d = data(n);
            let want = expect(&d);
            let mut h = BlockHasher::with_block(block);
            let mut seen = Vec::new();
            for piece in d.chunks(777) {
                h.update(piece);
                if let Some(c) = h.checkpoint()
                    && seen.last() != Some(c)
                {
                    seen.push(c.clone());
                }
            }
            assert_eq!(seen.len() as u64, (n as u64 - 1) / block, "size {n}");
            for c in seen {
                let c2 = HashCheckpoint::decode(&c.encode()).expect("decode");
                assert_eq!(c2, c);
                let mut r = BlockHasher::from_checkpoint(&c2, block).expect("restore");
                assert_eq!(r.hashed(), c.offset);
                r.update(&d[usize::try_from(c.offset).expect("fits")..]);
                assert_eq!(
                    r.finish().expect("digests"),
                    want,
                    "size {n}, resumed at {}",
                    c.offset
                );
            }
        }
    }

    #[test]
    fn bad_checkpoints_are_rejected() {
        let mut h = BlockHasher::with_block(1024);
        h.update(&data(3000));
        let c = h.checkpoint().expect("ckpt").clone();
        assert!(
            BlockHasher::from_checkpoint(&c, 2048).is_none(),
            "other block size"
        );
        let mut enc = c.encode();
        assert!(
            HashCheckpoint::decode(&enc[..enc.len() - 1]).is_none(),
            "truncated"
        );
        enc[0] = 99;
        assert!(HashCheckpoint::decode(&enc).is_none(), "unknown version");
        assert!(HashCheckpoint::decode(&[]).is_none());
        let mut wrong_stack = c.clone();
        wrong_stack.stack.pop();
        assert!(BlockHasher::from_checkpoint(&wrong_stack, 1024).is_none());
    }

    #[tokio::test]
    async fn frontier_hasher_matches_whole_file_hash() {
        use std::io::Write;
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let mut tmp = tempfile::tempfile().expect("tmp");
        tmp.write_all(&data).expect("write");
        let file = Arc::new(tmp);
        let map = Arc::new(Mutex::new(SegmentMap::new(data.len() as u64, 3, 1)));
        let cancel = CancellationToken::new();
        let share = HashShare::default();
        let task = tokio::spawn(follow_frontier(
            Arc::clone(&file),
            Arc::clone(&map),
            data.len() as u64,
            FollowOpts {
                block: 64 * 1024,
                resume: None,
                share: share.clone(),
                poll: Duration::from_millis(1),
            },
            cancel.clone(),
        ));
        // Complete segments out of order; the hasher must wait for the prefix.
        {
            let mut m = map.lock().expect("lock");
            let ids: Vec<_> = (0..3).filter_map(|_| m.claim(1).map(|c| c.id)).collect();
            for id in ids.into_iter().rev() {
                let (p, e) = m.bounds(id).expect("bounds");
                m.advance(id, e - p);
            }
        }
        let got = task.await.expect("join").expect("io").expect("digests");
        assert_eq!(got.blake3, blake3::hash(&data).to_hex().to_string());
        assert_eq!(got.sha256, expect(&data).sha256);
        assert_eq!(share.read_bytes.load(Ordering::Relaxed), data.len() as u64);
        assert!(share.latest.lock().expect("lock").is_some());
    }

    /// With a checkpoint, the prefix is not read again.
    #[tokio::test]
    async fn resumed_frontier_hasher_skips_the_prefix() {
        use std::io::Write;
        let block = 64 * 1024u64;
        let data = data(300_000);
        let mut h = BlockHasher::with_block(block);
        h.update(&data[..200_000]);
        let ckpt = h.checkpoint().expect("ckpt").clone();
        assert_eq!(ckpt.offset, 196_608);
        let mut tmp = tempfile::tempfile().expect("tmp");
        tmp.write_all(&data).expect("write");
        let map = Arc::new(Mutex::new(SegmentMap::new(data.len() as u64, 1, 1)));
        {
            let mut m = map.lock().expect("lock");
            let c = m.claim(1).expect("claim");
            let (p, e) = m.bounds(c.id).expect("bounds");
            m.advance(c.id, e - p);
        }
        let share = HashShare::default();
        let got = follow_frontier(
            Arc::new(tmp),
            map,
            data.len() as u64,
            FollowOpts {
                block,
                resume: Some(ckpt.clone()),
                share: share.clone(),
                poll: Duration::from_millis(1),
            },
            CancellationToken::new(),
        )
        .await
        .expect("io")
        .expect("digests");
        assert_eq!(got, expect(&data));
        assert_eq!(
            share.read_bytes.load(Ordering::Relaxed),
            data.len() as u64 - ckpt.offset
        );
    }
}
