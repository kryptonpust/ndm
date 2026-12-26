//! Joining two whole fragmented MP4 files, one with the picture and one with the sound.
//!
//! Nothing is coded anew: the fragments are copied, alternating by time, with a new
//! track number. In front of them comes an index, so that a player knows how long the
//! video is and finds any moment of it without reading the rest.

use std::io::{self, Read, Seek, SeekFrom, Write};

use crate::mp4::{self, Timing};
use crate::{HlsError, Rewrite, Side, bad, join_init_lasting, rewrite_fragment};

/// Largest fragment with its data, and largest start of a file.
const MAX_PART: u64 = 256 << 20;
const MAX_HEAD: u64 = 16 << 20;
/// Most fragments of a file.
const MAX_PARTS: usize = 1_000_000;

/// Why two files were not joined.
#[derive(Debug, thiserror::Error)]
pub enum JoinError {
    /// Reading or writing failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// One of the files is not what it should be.
    #[error(transparent)]
    Video(#[from] HlsError),
    /// The caller said so.
    #[error("stopped")]
    Stopped,
}

/// A fragment and its data.
struct Part {
    offset: u64,
    len: u64,
    /// In units of the track's timescale.
    start: u64,
    duration: u64,
}

struct Source<'a, R> {
    file: &'a mut R,
    init: Vec<u8>,
    timing: Timing,
    parts: Vec<Part>,
}

fn read_at<R: Read + Seek>(
    file: &mut R,
    at: u64,
    len: u64,
    max: u64,
) -> Result<Vec<u8>, JoinError> {
    if len > max {
        return Err(HlsError::TooLarge.into());
    }
    file.seek(SeekFrom::Start(at))?;
    let mut out = vec![0; usize::try_from(len).map_err(|_| HlsError::TooLarge)?];
    file.read_exact(&mut out)?;
    Ok(out)
}

impl<'a, R: Read + Seek> Source<'a, R> {
    fn open(file: &'a mut R) -> Result<Self, JoinError> {
        let end = file.seek(SeekFrom::End(0))?;
        let mut head = None;
        let mut parts: Vec<Part> = Vec::new();
        // May the next box still belong to the last fragment?
        let mut open = false;
        let mut at = 0;
        while at < end {
            let short = read_at(file, at, 8.min(end - at), 8)?;
            let (Some(size), Some(kind)) = (short.first_chunk::<4>(), short.get(4..8)) else {
                return Err(bad("the file is cut short").into());
            };
            let size = match u32::from_be_bytes(*size) {
                0 => end - at,
                1 if end - at >= 16 => {
                    let long = read_at(file, at + 8, 8, 8)?;
                    long.first_chunk().map_or(0, |b| u64::from_be_bytes(*b))
                }
                n => u64::from(n),
            };
            if size < 8 || size > end - at {
                return Err(bad("the file is cut short").into());
            }
            match kind {
                b"moov" if head.is_none() => {
                    let init = read_at(file, 0, at + size, MAX_HEAD)?;
                    let timing = Timing::of(&init)?;
                    head = Some((init, timing));
                }
                b"moof" => {
                    let (_, timing) = head
                        .as_ref()
                        .ok_or_else(|| bad("a fragment comes before the start of the video"))?;
                    let moof = read_at(file, at, size, MAX_HEAD)?;
                    let (start, duration) = timing.fragment(&moof)?;
                    let next = parts
                        .last()
                        .map_or(0, |p| p.start.saturating_add(p.duration));
                    if parts.len() >= MAX_PARTS {
                        return Err(HlsError::TooLarge.into());
                    }
                    parts.push(Part {
                        offset: at,
                        len: size,
                        start: start.unwrap_or(next),
                        duration,
                    });
                    open = true;
                }
                k if k.try_into().is_ok_and(mp4::dropped) => open = false,
                _ => {
                    if let Some(p) = parts.last_mut().filter(|_| open) {
                        p.len += size;
                    }
                }
            }
            at += size;
        }
        let (init, timing) = head.ok_or_else(|| bad("this is no MP4 file"))?;
        if parts.is_empty() {
            return Err(bad("the file has no fragments").into());
        }
        Ok(Self {
            file,
            init,
            timing,
            parts,
        })
    }

    fn seconds(&self, n: usize) -> Option<f64> {
        let p = self.parts.get(n)?;
        Some(p.start as f64 / f64::from(self.timing.timescale))
    }

    /// From the start of the video to the end of the last fragment.
    fn length(&self) -> f64 {
        let end = |p: &Part| p.start.saturating_add(p.duration);
        let end = self.parts.iter().map(end).max().unwrap_or(0);
        end as f64 / f64::from(self.timing.timescale)
    }
}

/// The index: `(size, duration)` of each stretch that begins with a picture fragment.
fn index(timescale: u32, first: u64, stretches: &[(u64, u64)]) -> Option<Vec<u8>> {
    let count = u16::try_from(stretches.len()).ok()?;
    let mut body = vec![1, 0, 0, 0];
    body.extend(1u32.to_be_bytes()); // the picture's track
    body.extend(timescale.to_be_bytes());
    body.extend(first.to_be_bytes());
    body.extend(0u64.to_be_bytes()); // begins right after the index
    body.extend([0, 0]);
    body.extend(count.to_be_bytes());
    for &(size, duration) in stretches {
        let size = u32::try_from(size).ok().filter(|s| s >> 31 == 0)?;
        body.extend(size.to_be_bytes());
        body.extend(u32::try_from(duration).ok()?.to_be_bytes());
        // Begins with a whole picture.
        body.extend(0x9000_0000u32.to_be_bytes());
    }
    mp4::boxed(*b"sidx", &body).ok()
}

/// Join the picture of `video` and the sound of `audio` into `out`, which is empty.
/// `stop` is asked now and then whether to give up.
pub fn join_files<R: Read + Seek, W: Write + Seek>(
    video: &mut R,
    audio: &mut R,
    out: &mut W,
    stop: impl Fn() -> bool,
) -> Result<(), JoinError> {
    let (mut v, mut a) = (Source::open(video)?, Source::open(audio)?);
    let seconds = v.length().max(a.length());
    let (head, joiner) = join_init_lasting(&v.init, &a.init, Some(seconds))?;
    out.write_all(&head)?;
    // Its size is known, its content only at the end. Without one the place stays unused.
    let mut place = mp4::boxed(*b"free", &vec![0; 32 + 12 * v.parts.len()])?;
    out.write_all(&place)?;

    let (mut nv, mut na, mut sequence) = (0, 0, 1);
    let mut stretches: Vec<(u64, u64)> = Vec::with_capacity(v.parts.len());
    // What comes before the first picture belongs to the first stretch.
    let mut early = 0;
    loop {
        if stop() {
            return Err(JoinError::Stopped);
        }
        let side = match (v.seconds(nv), a.seconds(na)) {
            (Some(v), Some(a)) if a < v => Side::Audio,
            (Some(_), _) => Side::Video,
            (None, Some(_)) => Side::Audio,
            (None, None) => break,
        };
        let (source, n) = match side {
            Side::Video => (&mut v, &mut nv),
            Side::Audio => (&mut a, &mut na),
        };
        let p = &source.parts[*n];
        let piece = read_at(source.file, p.offset, p.len, MAX_PART)?;
        let how = Rewrite {
            source_offset: p.offset,
            track: Some(joiner.track(side)),
        };
        let data = rewrite_fragment(&piece, how, &mut sequence)?;
        out.write_all(&data)?;
        let len = data.len() as u64;
        if side == Side::Video {
            let next = source.parts.get(*n + 1).map(|q| q.start);
            let lasts = next.map_or(p.duration, |q| q.saturating_sub(p.start));
            stretches.push((len + std::mem::take(&mut early), lasts));
        } else if let Some(s) = stretches.last_mut() {
            s.0 += len;
        } else {
            early += len;
        }
        *n += 1;
    }
    if let Some(i) = index(v.timing.timescale, v.parts[0].start, &stretches)
        && i.len() == place.len()
    {
        place = i;
        out.seek(SeekFrom::Start(head.len() as u64))?;
        out.write_all(&place)?;
    }
    out.flush()?;
    Ok(())
}
