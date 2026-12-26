//! Tiny synthetic fragmented MP4 files, for tests. Not playable (the sample
//! descriptions are stubs), but every box and offset the joiner reads is real.

fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

/// An initialisation section with one track: `handler` is `vide` or `soun`, `entry`
/// the sample description (`avc1`, `mp4a`, `encv`).
pub fn init(track: u32, handler: &[u8; 4], movie_timescale: u32, entry: &[u8; 4]) -> Vec<u8> {
    // version/flags, creation, modification, timescale, duration, ..., next track
    let mut mvhd = words(&[0, 0, 0, movie_timescale, 0]);
    mvhd.resize(96, 0);
    mvhd.extend(words(&[track + 1]));
    let mut tkhd = words(&[3, 0, 0, track, 0, 0]);
    tkhd.resize(84, 0);
    let mut hdlr = words(&[0, 0]);
    hdlr.extend_from_slice(handler);
    hdlr.resize(25, 0);
    let mut stsd = words(&[0, 1]);
    stsd.extend(boxed(entry, &[0; 8]));
    let stbl = boxed(b"stbl", &boxed(b"stsd", &stsd));
    let minf = boxed(b"minf", &stbl);
    // version/flags, creation, modification, timescale, duration, language
    let mdhd = boxed(b"mdhd", &words(&[0, 0, 0, 1000, 0, 0]));
    let mdia = boxed(b"mdia", &[mdhd, boxed(b"hdlr", &hdlr), minf].concat());
    let trak = boxed(b"trak", &[boxed(b"tkhd", &tkhd), mdia].concat());
    let trex = boxed(b"trex", &words(&[0, track, 1, 0, 0, 0]));
    let moov = [boxed(b"mvhd", &mvhd), trak, boxed(b"mvex", &trex)].concat();
    [boxed(b"ftyp", b"isom\0\0\0\0"), boxed(b"moov", &moov)].concat()
}

/// How a synthetic fragment says where its data is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Addressing {
    /// `default-base-is-moof` with a data offset.
    Moof,
    /// An explicit `base-data-offset`: the position of the `moof` in the file, which
    /// begins at this offset of the resource.
    Explicit(u64),
}

/// `styp`, `moof`, `mdat`: one fragment of `track` with the samples `samples`.
pub fn fragment(track: u32, sequence: u32, samples: &[&[u8]], addressing: Addressing) -> Vec<u8> {
    let styp = boxed(b"styp", b"msdh\0\0\0\0");
    let data: Vec<u8> = samples.concat();
    let moof = |base: Option<u64>, data_offset: u32| {
        let mfhd = boxed(b"mfhd", &words(&[0, sequence]));
        let tfhd = match base {
            None => words(&[0x2_0000, track]),
            Some(b) => [words(&[0x1, track]), b.to_be_bytes().to_vec()].concat(),
        };
        let mut trun = words(&[0x201, samples.len() as u32, data_offset]);
        for s in samples {
            trun.extend(words(&[s.len() as u32]));
        }
        let traf = [
            boxed(b"tfhd", &tfhd),
            boxed(b"tfdt", &words(&[0, sequence * 1000])),
            boxed(b"trun", &trun),
        ]
        .concat();
        boxed(b"moof", &[mfhd, boxed(b"traf", &traf)].concat())
    };
    let base = match addressing {
        Addressing::Moof => None,
        Addressing::Explicit(at) => Some(at + styp.len() as u64),
    };
    let size = moof(base, 0).len() as u32;
    [styp, moof(base, size + 8), boxed(b"mdat", &data)].concat()
}

/// One fragment with the samples of two tracks, as muxed files have them: the second
/// track's data follows the first's, and neither says `default-base-is-moof`, so the
/// second counts from where the first ends.
pub fn muxed_fragment(first: &[u8], second: &[u8]) -> Vec<u8> {
    let traf = |track: u32, len: usize, data_offset: Option<u32>| {
        let tfhd = words(&[0, track]);
        let trun = match data_offset {
            Some(o) => words(&[0x201, 1, o, len as u32]),
            None => words(&[0x200, 1, len as u32]),
        };
        boxed(
            b"traf",
            &[boxed(b"tfhd", &tfhd), boxed(b"trun", &trun)].concat(),
        )
    };
    let moof = |offset: u32| {
        let mfhd = boxed(b"mfhd", &words(&[0, 1]));
        let trafs = [
            traf(1, first.len(), Some(offset)),
            traf(2, second.len(), None),
        ];
        boxed(b"moof", &[mfhd, trafs.concat()].concat())
    };
    let size = moof(0).len() as u32;
    [moof(size + 8), boxed(b"mdat", &[first, second].concat())].concat()
}

/// A segment index (`sidx`) for fragments that follow it: the size of each in bytes
/// and its playing time in units of `timescale`.
pub fn sidx(timescale: u32, pieces: &[(u32, u32)]) -> Vec<u8> {
    // version/flags, track, timescale, earliest time, first offset, reserved and count
    let mut body = words(&[0, 1, timescale, 0, 0, pieces.len() as u32]);
    for &(size, duration) in pieces {
        body.extend(words(&[size, duration, 0x9000_0000]));
    }
    boxed(b"sidx", &body)
}

fn walk(data: &[u8]) -> Vec<(&[u8], usize, &[u8])> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= data.len() {
        let mut size = [0; 4];
        size.copy_from_slice(&data[at..at + 4]);
        let size = u32::from_be_bytes(size) as usize;
        if size < 8 || at + size > data.len() {
            break;
        }
        out.push((&data[at + 4..at + 8], at, &data[at + 8..at + size]));
        at += size;
    }
    out
}

fn word(data: &[u8], at: usize) -> u32 {
    let mut b = [0; 4];
    b.copy_from_slice(&data[at..at + 4]);
    u32::from_be_bytes(b)
}

/// The fragments of a file made of [`fragment`]s (rewritten or not), as
/// `(sequence, track, data the run points at)`.
pub fn read_fragments(file: &[u8]) -> Vec<(u32, u32, Vec<u8>)> {
    let mut out = Vec::new();
    for (kind, start, body) in walk(file) {
        if kind != b"moof" {
            continue;
        }
        let mut sequence = 0;
        for (kind, _, body) in walk(body) {
            if kind == b"mfhd" {
                sequence = word(body, 4);
            }
            if kind != b"traf" {
                continue;
            }
            let (mut track, mut offset, mut len) = (0, 0, 0);
            for (kind, _, b) in walk(body) {
                if kind == b"tfhd" {
                    track = word(b, 4);
                }
                if kind == b"trun" {
                    offset = word(b, 8) as usize;
                    len = (0..word(b, 4) as usize)
                        .map(|n| word(b, 12 + 4 * n) as usize)
                        .sum();
                }
            }
            out.push((
                sequence,
                track,
                file[start + offset..start + offset + len].to_vec(),
            ));
        }
    }
    out
}

/// `(handler, track number)` of each track of an initialisation section.
pub fn read_tracks(file: &[u8]) -> Vec<(Vec<u8>, u32)> {
    let inner = |data: &[u8], want: &[u8]| -> Vec<u8> {
        walk(data)
            .into_iter()
            .find(|(k, _, _)| *k == want)
            .map(|(_, _, b)| b.to_vec())
            .unwrap_or_default()
    };
    walk(&inner(file, b"moov"))
        .into_iter()
        .filter(|(k, _, _)| *k == b"trak")
        .map(|(_, _, trak)| {
            let id = word(&inner(trak, b"tkhd"), 12);
            let handler = inner(&inner(trak, b"mdia"), b"hdlr")[8..12].to_vec();
            (handler, id)
        })
        .collect()
}
