//! The segmented progress bar: one segment per part, merged to at most 16.

use crate::input::PartInput;

/// At most this many segments are returned (a 4 px bar has no room for more).
pub const MAX_SEGMENTS: usize = 16;

/// Whose bytes a segment shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    /// This computer (`ink`).
    This,
    /// Another of the person's devices (`peer`).
    Peer,
    /// Not moving: paused, waiting or failed (`line-strong`).
    Waiting,
}

/// One segment of the bar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Segment {
    /// Share of the file's length, 0..=1; all shares add up to 1.
    pub share: f32,
    /// How much of this segment is filled from its left edge, 0..=1.
    pub fill: f32,
    /// Whose colour the fill takes.
    pub who: Who,
}

/// Build the bar for a job.
///
/// `moving` is false for paused, waiting and failed jobs (their fill shows as
/// [`Who::Waiting`]). Without part information (the daemon has not planned
/// the parts yet, or the transfer has no ranges) the bar is one segment filled
/// by `bytes_done / total`.
pub fn segments(
    parts: &[PartInput],
    bytes_done: u64,
    total: Option<u64>,
    moving: bool,
) -> Vec<Segment> {
    let parts: Vec<&PartInput> = parts.iter().filter(|p| p.end > p.start).collect();
    let who = |peer: bool| {
        if !moving {
            Who::Waiting
        } else if peer {
            Who::Peer
        } else {
            Who::This
        }
    };
    if parts.is_empty() {
        let fill = match total {
            Some(t) if t > 0 => (bytes_done as f64 / t as f64).clamp(0.0, 1.0) as f32,
            _ => 0.0,
        };
        return vec![Segment {
            share: 1.0,
            fill,
            who: who(false),
        }];
    }
    let all_len: u64 = parts.iter().map(|p| p.end - p.start).sum();
    let group = parts.len().div_ceil(MAX_SEGMENTS);
    parts
        .chunks(group)
        .map(|chunk| {
            let len: u64 = chunk.iter().map(|p| p.end - p.start).sum();
            let done: u64 = chunk.iter().map(|p| p.done.min(p.end - p.start)).sum();
            Segment {
                share: (len as f64 / all_len as f64) as f32,
                fill: (done as f64 / len as f64) as f32,
                who: who(chunk.iter().all(|p| p.peer)),
            }
        })
        .collect()
}

/// One cell of the piece map in the details pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Piece {
    /// Written (`ink`).
    Finished,
    /// Being fetched right now (`line-strong`).
    InFlight,
    /// Written by another device (`peer`).
    Peer,
    /// Not started (`surface-2`).
    Empty,
}

/// A grid of `n` cells covering the file.
pub fn pieces(parts: &[PartInput], bytes_done: u64, total: Option<u64>, n: usize) -> Vec<Piece> {
    let total = total.unwrap_or(0);
    if n == 0 || total == 0 {
        return vec![Piece::Empty; n];
    }
    let cell = total as f64 / n as f64;
    (0..n)
        .map(|i| {
            let mid = ((i as f64 + 0.5) * cell) as u64;
            if parts.is_empty() {
                return if mid < bytes_done {
                    Piece::Finished
                } else {
                    Piece::Empty
                };
            }
            let Some(p) = parts.iter().find(|p| mid >= p.start && mid < p.end) else {
                return Piece::Empty;
            };
            let frontier = p.start + p.done;
            if mid < frontier {
                if p.peer { Piece::Peer } else { Piece::Finished }
            } else if p.active && (mid - frontier) as f64 <= cell * 1.5 {
                Piece::InFlight
            } else {
                Piece::Empty
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(start: u64, end: u64, done: u64) -> PartInput {
        PartInput {
            start,
            end,
            done,
            active: done < end - start,
            peer: false,
        }
    }

    #[test]
    fn without_parts_one_segment_by_bytes() {
        let s = segments(&[], 25, Some(100), true);
        assert_eq!(
            s,
            vec![Segment {
                share: 1.0,
                fill: 0.25,
                who: Who::This
            }]
        );
        let s = segments(&[], 25, None, true);
        assert_eq!(s[0].fill, 0.0);
    }

    #[test]
    fn one_segment_per_part() {
        let parts = [part(0, 100, 100), part(100, 200, 50), part(200, 400, 0)];
        let s = segments(&parts, 150, Some(400), true);
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].fill, 1.0);
        assert_eq!(s[1].fill, 0.5);
        assert!((s[2].share - 0.5).abs() < 1e-6);
        assert!((s.iter().map(|x| x.share).sum::<f32>() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn merges_to_at_most_sixteen_and_keeps_totals() {
        for n in [17usize, 31, 32, 33, 100, 1000] {
            let parts: Vec<PartInput> = (0..n as u64)
                .map(|i| part(i * 10, i * 10 + 10, if i % 2 == 0 { 10 } else { 0 }))
                .collect();
            let s = segments(&parts, 0, Some(n as u64 * 10), true);
            assert!(
                s.len() <= MAX_SEGMENTS,
                "{n} parts gave {} segments",
                s.len()
            );
            assert!((s.iter().map(|x| x.share).sum::<f32>() - 1.0).abs() < 1e-4);
            let filled: f32 = s.iter().map(|x| x.share * x.fill).sum();
            let expect = parts.iter().map(|p| p.done).sum::<u64>() as f32 / (n as f32 * 10.0);
            assert!((filled - expect).abs() < 1e-4, "{n}: {filled} vs {expect}");
        }
    }

    #[test]
    fn exactly_sixteen_parts_are_not_merged() {
        let parts: Vec<PartInput> = (0..16u64).map(|i| part(i, i + 1, 0)).collect();
        assert_eq!(segments(&parts, 0, Some(16), true).len(), 16);
    }

    #[test]
    fn who_follows_state_and_device() {
        let mut parts = vec![part(0, 10, 5), part(10, 20, 5)];
        parts[1].peer = true;
        let s = segments(&parts, 10, Some(20), true);
        assert_eq!((s[0].who, s[1].who), (Who::This, Who::Peer));
        let s = segments(&parts, 10, Some(20), false);
        assert_eq!((s[0].who, s[1].who), (Who::Waiting, Who::Waiting));
        // a merged group that mixes devices counts as this computer
        let many: Vec<PartInput> = (0..32u64)
            .map(|i| PartInput {
                peer: i == 0,
                ..part(i, i + 1, 0)
            })
            .collect();
        assert_eq!(segments(&many, 0, Some(32), true)[0].who, Who::This);
    }

    #[test]
    fn zero_length_parts_are_ignored() {
        let parts = [part(0, 0, 0), part(0, 10, 10)];
        let s = segments(&parts, 10, Some(10), true);
        assert_eq!(s.len(), 1);
    }

    #[test]
    fn piece_map() {
        let parts = [part(0, 50, 50), part(50, 100, 10)];
        let p = pieces(&parts, 60, Some(100), 10);
        assert_eq!(p.iter().filter(|x| **x == Piece::Finished).count(), 6);
        assert_eq!(p[6], Piece::InFlight);
        assert_eq!(p[9], Piece::Empty);
        assert_eq!(
            pieces(&[], 50, Some(100), 4),
            vec![Piece::Finished, Piece::Finished, Piece::Empty, Piece::Empty]
        );
        assert_eq!(pieces(&[], 50, None, 3), vec![Piece::Empty; 3]);
    }
}
