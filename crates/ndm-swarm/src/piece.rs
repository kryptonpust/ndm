//! The piece grid and piece hashes.
//!
//! Pieces are aligned subtrees of BLAKE3's chunk tree, so the hash of the whole file
//! follows from the piece hashes alone, without reading the file again.

use std::fmt;
use std::ops::Range;

use blake3::hazmat::{HasherExt, Mode, merge_subtrees_non_root, merge_subtrees_root};

/// 8 MiB.
pub const DEFAULT_PIECE_SIZE: u64 = 8 << 20;
/// Smallest piece allowed: one BLAKE3 chunk.
pub(crate) const MIN_PIECE_LOG2: u8 = 10;
/// Largest piece allowed (64 MiB): a piece is held in memory until it is verified.
pub(crate) const MAX_PIECE_LOG2: u8 = 26;
/// Most pieces of one file (8 TiB at the default size).
pub(crate) const MAX_PIECES: u32 = 1 << 20;

/// BLAKE3 chaining value of a piece (of a file with only one piece: its BLAKE3 hash).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PieceHash(pub [u8; 32]);

impl fmt::Debug for PieceHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PieceHash({})", hex::encode(&self.0[..4]))
    }
}

/// How a file of a certain size is cut into pieces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PieceGrid {
    size: u64,
    log2: u8,
}

impl PieceGrid {
    /// `None` for an empty file, a piece size that is not a power of two within
    /// 1 KiB..=64 MiB, or too many pieces.
    pub fn new(size: u64, piece_size: u64) -> Option<Self> {
        if !piece_size.is_power_of_two() {
            return None;
        }
        Self::from_log2(size, u8::try_from(piece_size.trailing_zeros()).ok()?)
    }

    pub(crate) fn from_log2(size: u64, log2: u8) -> Option<Self> {
        let ok = size > 0
            && (MIN_PIECE_LOG2..=MAX_PIECE_LOG2).contains(&log2)
            && size.div_ceil(1 << log2) <= u64::from(MAX_PIECES);
        ok.then_some(Self { size, log2 })
    }

    pub(crate) fn log2(&self) -> u8 {
        self.log2
    }

    /// Size of the file.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Size of every piece but the last.
    pub fn piece_size(&self) -> u64 {
        1 << self.log2
    }

    /// Number of pieces.
    pub fn count(&self) -> u32 {
        u32::try_from(self.size.div_ceil(self.piece_size())).unwrap_or(MAX_PIECES)
    }

    /// The bytes of piece `i`, which must exist.
    pub fn range(&self, i: u32) -> Range<u64> {
        let start = u64::from(i) << self.log2;
        start..(start + self.piece_size()).min(self.size)
    }

    /// Length of piece `i`.
    pub fn piece_len(&self, i: u32) -> u64 {
        let r = self.range(i);
        r.end.saturating_sub(r.start)
    }

    /// Hash the data of piece `i`.
    pub fn hash(&self, i: u32, data: &[u8]) -> PieceHash {
        let mut h = blake3::Hasher::new();
        if self.count() == 1 {
            return PieceHash(*h.update(data).finalize().as_bytes());
        }
        h.set_input_offset(self.range(i).start);
        PieceHash(h.update(data).finalize_non_root())
    }

    /// The BLAKE3 hash of the file. `None` unless `hashes` has one for every piece.
    pub fn root(&self, hashes: &[PieceHash]) -> Option<[u8; 32]> {
        if hashes.len() != self.count() as usize {
            return None;
        }
        // Subtrees to the left of the current piece, the largest first.
        let mut stack: Vec<[u8; 32]> = Vec::new();
        let (last, full) = hashes.split_last()?;
        for (i, h) in full.iter().enumerate() {
            let mut cv = h.0;
            let mut n = i + 1;
            while n & 1 == 0 {
                cv = merge_subtrees_non_root(&stack.pop()?, &cv, Mode::Hash);
                n >>= 1;
            }
            stack.push(cv);
        }
        let mut cv = last.0;
        while stack.len() > 1 {
            cv = merge_subtrees_non_root(&stack.pop()?, &cv, Mode::Hash);
        }
        Some(match stack.pop() {
            Some(left) => *merge_subtrees_root(&left, &cv, Mode::Hash).as_bytes(),
            None => cv,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn grid_limits() {
        assert!(PieceGrid::new(0, 1024).is_none());
        assert!(PieceGrid::new(1, 1000).is_none());
        assert!(PieceGrid::new(1, 512).is_none());
        assert!(PieceGrid::new(1, 1 << 27).is_none());
        assert!(PieceGrid::new(u64::MAX, 1 << 26).is_none());
        let g = PieceGrid::new(DEFAULT_PIECE_SIZE + 1, DEFAULT_PIECE_SIZE).expect("grid");
        assert_eq!(
            (g.count(), g.piece_len(0), g.piece_len(1)),
            (2, DEFAULT_PIECE_SIZE, 1)
        );
    }

    proptest! {
        #[test]
        fn piece_hashes_give_the_file_hash(len in 1usize..70_000, log2 in 10u8..14) {
            let data: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
            let g = PieceGrid::from_log2(len as u64, log2).expect("grid");
            let hashes: Vec<_> = (0..g.count())
                .map(|i| {
                    let r = g.range(i);
                    g.hash(i, &data[r.start as usize..r.end as usize])
                })
                .collect();
            prop_assert_eq!(g.root(&hashes), Some(*blake3::hash(&data).as_bytes()));
            prop_assert_eq!(g.root(&hashes[1..]), None);
        }
    }
}
