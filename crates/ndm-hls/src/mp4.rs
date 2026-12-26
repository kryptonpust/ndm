//! Just enough of ISO BMFF (MP4) to put the picture of one fragmented file and the
//! sound of another into one: a joined initialisation section, and fragments that
//! carry their new track number and a rising sequence number.
//!
//! Only known paths are walked, so nesting cannot run away, and every read is checked
//! against the box it is in.

use crate::{ByteRange, HlsError, bad};

/// Most boxes beside each other; far more than any real piece has.
const MAX_BOXES: usize = 20_000;

/// One box inside a slice.
#[derive(Debug, Clone, Copy)]
struct Mp4Box<'a> {
    kind: [u8; 4],
    /// Offset of the box in the slice it was found in.
    start: usize,
    /// The whole box.
    all: &'a [u8],
    /// Without the header.
    body: &'a [u8],
}

fn u32_at(data: &[u8], at: usize) -> Result<u32, HlsError> {
    let bytes = at
        .checked_add(4)
        .and_then(|end| data.get(at..end))
        .ok_or_else(|| bad("a box is cut short"))?;
    let mut b = [0; 4];
    b.copy_from_slice(bytes);
    Ok(u32::from_be_bytes(b))
}

fn u64_at(data: &[u8], at: usize) -> Result<u64, HlsError> {
    let high = u32_at(data, at)?;
    let low = u32_at(data, at.saturating_add(4))?;
    Ok(u64::from(high) << 32 | u64::from(low))
}

fn put_u32(data: &mut [u8], at: usize, value: u32) -> Result<(), HlsError> {
    at.checked_add(4)
        .and_then(|end| data.get_mut(at..end))
        .ok_or_else(|| bad("a box is cut short"))?
        .copy_from_slice(&value.to_be_bytes());
    Ok(())
}

/// The boxes that make up `data`.
fn boxes(data: &[u8]) -> Result<Vec<Mp4Box<'_>>, HlsError> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let rest = &data[at..];
        let short = u32_at(rest, 0)?;
        let mut kind = [0; 4];
        kind.copy_from_slice(rest.get(4..8).ok_or_else(|| bad("a box is cut short"))?);
        let (size, header) = match short {
            0 => (rest.len(), 8),
            1 => {
                let large = u64_at(rest, 8)?;
                (
                    usize::try_from(large).map_err(|_| bad("a box is too large"))?,
                    16,
                )
            }
            n => (n as usize, 8),
        };
        if size < header || size > rest.len() {
            return Err(bad("a box has an impossible size"));
        }
        if out.len() >= MAX_BOXES {
            return Err(HlsError::TooLarge);
        }
        out.push(Mp4Box {
            kind,
            start: at,
            all: &rest[..size],
            body: &rest[header..size],
        });
        at += size;
    }
    Ok(out)
}

fn find<'a>(list: &[Mp4Box<'a>], kind: &[u8; 4]) -> Option<Mp4Box<'a>> {
    list.iter().find(|b| b.kind == *kind).copied()
}

fn child<'a>(body: &'a [u8], kind: &[u8; 4]) -> Result<Mp4Box<'a>, HlsError> {
    find(&boxes(body)?, kind)
        .ok_or_else(|| HlsError::Malformed(format!("no {} box", String::from_utf8_lossy(kind))))
}

/// A box around `body`.
pub(crate) fn boxed(kind: [u8; 4], body: &[u8]) -> Result<Vec<u8>, HlsError> {
    let size = u32::try_from(body.len() + 8).map_err(|_| HlsError::TooLarge)?;
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(body);
    Ok(out)
}

/// The box's version byte.
fn version(body: &[u8]) -> Result<u8, HlsError> {
    body.first().copied().ok_or_else(|| bad("a box is empty"))
}

/// What one input of the join has to say.
struct Track {
    trak: Vec<u8>,
    trex: Vec<u8>,
    /// Its number in the input.
    id: u32,
    movie_timescale: u32,
    mvhd: Vec<u8>,
    ftyp: Vec<u8>,
}

fn tkhd_id_at(tkhd: &[u8]) -> Result<usize, HlsError> {
    // version/flags, creation, modification (4 or 8 bytes each), track number.
    Ok(if version(tkhd)? == 1 { 20 } else { 12 })
}

fn handler(trak_body: &[u8]) -> Result<[u8; 4], HlsError> {
    let mdia = child(trak_body, b"mdia")?;
    let hdlr = child(mdia.body, b"hdlr")?;
    let mut kind = [0; 4];
    kind.copy_from_slice(
        hdlr.body
            .get(8..12)
            .ok_or_else(|| bad("a box is cut short"))?,
    );
    Ok(kind)
}

/// Refuse sample descriptions that say the samples are encrypted.
fn check_trak(trak_body: &[u8]) -> Result<(), HlsError> {
    let mdia = child(trak_body, b"mdia")?;
    let minf = child(mdia.body, b"minf")?;
    let stbl = child(minf.body, b"stbl")?;
    let stsd = child(stbl.body, b"stsd")?;
    let entries = stsd
        .body
        .get(8..)
        .ok_or_else(|| bad("a box is cut short"))?;
    if boxes(entries)?
        .iter()
        .any(|e| matches!(&e.kind, b"encv" | b"enca"))
    {
        return Err(HlsError::Encrypted);
    }
    Ok(())
}

/// An initialisation section must be one, and must not be of encrypted video.
pub fn check_init(init: &[u8]) -> Result<(), HlsError> {
    let moov = child(init, b"moov")?;
    for b in boxes(moov.body)? {
        if b.kind == *b"trak" {
            check_trak(b.body)?;
        }
    }
    Ok(())
}

/// The track of kind `want` (`vide`, `soun`) of an initialisation section; with only
/// one track, that one.
fn read_track(init: &[u8], want: [u8; 4]) -> Result<Track, HlsError> {
    check_init(init)?;
    let top = boxes(init)?;
    let moov = find(&top, b"moov").ok_or_else(|| bad("no moov box"))?;
    let inside = boxes(moov.body)?;
    let traks: Vec<_> = inside.iter().filter(|b| b.kind == *b"trak").collect();
    let mut trak = None;
    for t in &traks {
        if handler(t.body)? == want {
            trak = Some(**t);
            break;
        }
    }
    let trak = match (trak, traks.as_slice()) {
        (Some(t), _) => t,
        (None, [only]) => **only,
        _ => {
            return Err(bad(
                "the initialisation section has no track of the wanted kind",
            ));
        }
    };
    let tkhd = child(trak.body, b"tkhd")?;
    let id = u32_at(tkhd.body, tkhd_id_at(tkhd.body)?)?;
    let mvhd = find(&inside, b"mvhd").ok_or_else(|| bad("no mvhd box"))?;
    let scale_at = if version(mvhd.body)? == 1 { 20 } else { 12 };
    let movie_timescale = u32_at(mvhd.body, scale_at)?;
    if movie_timescale == 0 {
        return Err(bad("a timescale of zero"));
    }
    let mvex = find(&inside, b"mvex").ok_or_else(|| bad("not a fragmented MP4"))?;
    let mut trex = None;
    for b in boxes(mvex.body)? {
        if b.kind == *b"trex" && u32_at(b.body, 4)? == id {
            trex = Some(b);
        }
    }
    Ok(Track {
        trak: trak.all.to_vec(),
        trex: trex
            .ok_or_else(|| bad("no trex box for the track"))?
            .all
            .to_vec(),
        id,
        movie_timescale,
        mvhd: mvhd.all.to_vec(),
        ftyp: find(&top, b"ftyp").map_or_else(Vec::new, |b| b.all.to_vec()),
    })
}

/// Zero the duration field(s) and return the version.
fn clear_duration(body: &mut [u8], v0_at: usize, v1_at: usize) -> Result<(), HlsError> {
    if version(body)? == 1 {
        put_u32(body, v1_at, 0)?;
        put_u32(body, v1_at + 4, 0)
    } else {
        put_u32(body, v0_at, 0)
    }
}

/// `trak` with the track number `id`, its edit list in the timescale of the joined movie.
fn renumber_trak(trak: &[u8], id: u32, from: u32, to: u32) -> Result<Vec<u8>, HlsError> {
    let outer = boxes(trak)?;
    let body = outer.first().ok_or_else(|| bad("no trak box"))?.body;
    let mut out = Vec::new();
    for b in boxes(body)? {
        match &b.kind {
            b"tkhd" => {
                let mut tkhd = b.body.to_vec();
                let at = tkhd_id_at(&tkhd)?;
                put_u32(&mut tkhd, at, id)?;
                clear_duration(&mut tkhd, 20, 28)?;
                out.extend(boxed(*b"tkhd", &tkhd)?);
            }
            b"edts" => {
                let mut edts = Vec::new();
                for e in boxes(b.body)? {
                    if e.kind == *b"elst" {
                        edts.extend(boxed(*b"elst", &rescale_elst(e.body, from, to)?)?);
                    } else {
                        edts.extend_from_slice(e.all);
                    }
                }
                out.extend(boxed(*b"edts", &edts)?);
            }
            // Refers to other tracks by their old numbers.
            b"tref" => {}
            _ => out.extend_from_slice(b.all),
        }
    }
    boxed(*b"trak", &out)
}

fn rescale_elst(body: &[u8], from: u32, to: u32) -> Result<Vec<u8>, HlsError> {
    let mut out = body.to_vec();
    if from == to {
        return Ok(out);
    }
    let long = version(body)? == 1;
    let step = if long { 20 } else { 12 };
    let count = u32_at(body, 4)? as usize;
    if count > body.len() / step {
        return Err(bad("an edit list is cut short"));
    }
    for n in 0..count {
        let at = 8 + n * step;
        let old = if long {
            u64_at(body, at)?
        } else {
            u64::from(u32_at(body, at)?)
        };
        let new = u128::from(old) * u128::from(to) / u128::from(from);
        if long {
            let new = u64::try_from(new).map_err(|_| bad("an edit is too long"))?;
            put_u32(&mut out, at, (new >> 32) as u32)?;
            put_u32(&mut out, at + 4, new as u32)?;
        } else {
            let new = u32::try_from(new).map_err(|_| bad("an edit is too long"))?;
            put_u32(&mut out, at, new)?;
        }
    }
    Ok(out)
}

fn renumber_trex(trex: &[u8], id: u32) -> Result<Vec<u8>, HlsError> {
    let mut out = trex.to_vec();
    // header, version/flags, track number
    put_u32(&mut out, 12, id)?;
    Ok(out)
}

/// What tells the time of a track's fragments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Timing {
    /// Units in a second.
    pub(crate) timescale: u32,
    /// How long a sample lasts that does not say.
    default_duration: u32,
}

impl Timing {
    /// Of the only track of an initialisation section.
    pub(crate) fn of(init: &[u8]) -> Result<Self, HlsError> {
        let moov = child(init, b"moov")?;
        let trak = child(moov.body, b"trak")?;
        let mdhd = child(child(trak.body, b"mdia")?.body, b"mdhd")?.body;
        let timescale = u32_at(mdhd, if version(mdhd)? == 1 { 20 } else { 12 })?;
        if timescale == 0 {
            return Err(bad("a timescale of zero"));
        }
        let mvex = child(moov.body, b"mvex").map_err(|_| bad("not a fragmented MP4"))?;
        Ok(Self {
            timescale,
            default_duration: u32_at(child(mvex.body, b"trex")?.body, 12)?,
        })
    }

    /// When a fragment (its `moof` box) begins, if it says so, and how long it lasts.
    pub(crate) fn fragment(&self, moof: &[u8]) -> Result<(Option<u64>, u64), HlsError> {
        let traf = child(child(moof, b"moof")?.body, b"traf")?;
        let inside = boxes(traf.body)?;
        let tfhd = find(&inside, b"tfhd")
            .ok_or_else(|| bad("no tfhd box"))?
            .body;
        let flags = u32_at(tfhd, 0)?;
        let mut default = self.default_duration;
        if flags & DEFAULT_DURATION != 0 {
            let before = [(BASE_DATA_OFFSET, 8), (SAMPLE_DESCRIPTION, 4)];
            let skip: usize = before
                .iter()
                .map(|&(f, n)| if flags & f != 0 { n } else { 0 })
                .sum();
            default = u32_at(tfhd, 8 + skip)?;
        }
        let start = match find(&inside, b"tfdt") {
            Some(t) if version(t.body)? == 1 => Some(u64_at(t.body, 4)?),
            Some(t) => Some(u64::from(u32_at(t.body, 4)?)),
            None => None,
        };
        let mut lasts = 0u64;
        for run in inside.iter().filter(|b| b.kind == *b"trun") {
            let flags = u32_at(run.body, 0)?;
            let count = u32_at(run.body, 4)?;
            if flags & DURATIONS == 0 {
                lasts = lasts.saturating_add(u64::from(count) * u64::from(default));
                continue;
            }
            let four = |f: u32| if flags & f != 0 { 4 } else { 0 };
            let each = 4 + four(SIZES) + four(SAMPLE_FLAGS) + four(COMPOSITION);
            let mut at = 8 + four(DATA_OFFSET) + four(FIRST_FLAGS);
            // Ends at the latest where the box does.
            for _ in 0..count {
                lasts = lasts.saturating_add(u64::from(u32_at(run.body, at)?));
                at += each;
            }
        }
        Ok((start, lasts))
    }
}

/// Which input a fragment comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The picture: track 1 of the joined file.
    Video,
    /// The sound: track 2.
    Audio,
}

/// Renumbers the fragments of the two inputs of [`join_init`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Joiner {
    video: u32,
    audio: u32,
}

impl Joiner {
    /// The track change for fragments of `side`.
    pub fn track(&self, side: Side) -> (u32, u32) {
        match side {
            Side::Video => (self.video, 1),
            Side::Audio => (self.audio, 2),
        }
    }
}

/// One initialisation section with the picture of `video` as track 1 and the sound of
/// `audio` as track 2.
pub fn join_init(video: &[u8], audio: &[u8]) -> Result<(Vec<u8>, Joiner), HlsError> {
    join_init_lasting(video, audio, None)
}

/// [`join_init`], saying how many seconds the whole lasts if that is known.
pub fn join_init_lasting(
    video: &[u8],
    audio: &[u8],
    seconds: Option<f64>,
) -> Result<(Vec<u8>, Joiner), HlsError> {
    let v = read_track(video, *b"vide")?;
    let a = read_track(audio, *b"soun")?;
    let mut mvhd = v.mvhd.clone();
    let body = mvhd.get_mut(8..).ok_or_else(|| bad("a box is cut short"))?;
    clear_duration(body, 16, 24)?;
    // `next_track_ID` is the last field.
    let end = mvhd.len();
    put_u32(&mut mvhd, end.saturating_sub(4), 3)?;

    let mut moov = mvhd;
    moov.extend(renumber_trak(
        &v.trak,
        1,
        v.movie_timescale,
        v.movie_timescale,
    )?);
    moov.extend(renumber_trak(
        &a.trak,
        2,
        a.movie_timescale,
        v.movie_timescale,
    )?);
    let mut mvex = Vec::new();
    if let Some(s) = seconds {
        let lasts = (s * f64::from(v.movie_timescale)) as u64;
        let mut mehd = vec![1, 0, 0, 0];
        mehd.extend(lasts.to_be_bytes());
        mvex.extend(boxed(*b"mehd", &mehd)?);
    }
    mvex.extend(renumber_trex(&v.trex, 1)?);
    mvex.extend(renumber_trex(&a.trex, 2)?);
    moov.extend(boxed(*b"mvex", &mvex)?);

    let mut out = v.ftyp;
    out.extend(boxed(*b"moov", &moov)?);
    Ok((
        out,
        Joiner {
            video: v.id,
            audio: a.id,
        },
    ))
}

/// How to rewrite one piece.
#[derive(Debug, Clone, Copy, Default)]
pub struct Rewrite {
    /// Where the piece starts in its resource (the start of its byte range), for
    /// fragments that give the position of their data from the start of the file.
    pub source_offset: u64,
    /// Keep only this track and give it another number: `(from, to)`.
    pub track: Option<(u32, u32)>,
}

// `tfhd` flags.
const BASE_DATA_OFFSET: u32 = 0x1;
const SAMPLE_DESCRIPTION: u32 = 0x2;
const DEFAULT_DURATION: u32 = 0x8;
const DEFAULT_SIZE: u32 = 0x10;
const DEFAULT_BASE_IS_MOOF: u32 = 0x2_0000;
// `trun` flags.
const DATA_OFFSET: u32 = 0x1;
const FIRST_FLAGS: u32 = 0x4;
const DURATIONS: u32 = 0x100;
const SIZES: u32 = 0x200;
const SAMPLE_FLAGS: u32 = 0x400;
const COMPOSITION: u32 = 0x800;

/// A `data_offset` to fill in once the length of the new `moof` is known.
struct Patch {
    /// Where in the new `traf` list.
    at: usize,
    /// Where in the input piece the run's data is.
    data: i128,
}

/// What a `traf` says about where its data is.
struct Traf {
    bytes: Vec<u8>,
    patches: Vec<Patch>,
    /// End of its data in the input, if the sizes are known.
    data_end: Option<i128>,
    keep: bool,
}

fn run_length(trun: &[u8], default_size: Option<u32>) -> Result<Option<u64>, HlsError> {
    let flags = u32_at(trun, 0)? & 0x00ff_ffff;
    let count = u64::from(u32_at(trun, 4)?);
    let mut at = 8;
    if flags & DATA_OFFSET != 0 {
        at += 4;
    }
    if flags & FIRST_FLAGS != 0 {
        at += 4;
    }
    let field = |f: u32| if flags & f != 0 { 4usize } else { 0 };
    let each = field(DURATIONS) + field(SIZES) + field(SAMPLE_FLAGS) + field(COMPOSITION);
    let table = count.saturating_mul(each as u64);
    if table > trun.len().saturating_sub(at) as u64 {
        return Err(bad("a list of samples is cut short"));
    }
    if flags & SIZES == 0 {
        return Ok(default_size.map(|s| count.saturating_mul(u64::from(s))));
    }
    let skip = field(DURATIONS);
    let mut total = 0u64;
    let mut pos = at;
    for _ in 0..count {
        total = total.saturating_add(u64::from(u32_at(trun, pos + skip)?));
        pos += each;
    }
    Ok(Some(total))
}

fn rewrite_traf(
    traf: &[u8],
    how: Rewrite,
    moof_start: usize,
    previous_end: Option<i128>,
    first: bool,
) -> Result<Traf, HlsError> {
    let inside = boxes(traf)?;
    let tfhd = find(&inside, b"tfhd")
        .ok_or_else(|| bad("no tfhd box"))?
        .body;
    let flags = u32_at(tfhd, 0)? & 0x00ff_ffff;
    let version_flags = u32_at(tfhd, 0)?;
    let id = u32_at(tfhd, 4)?;
    let mut at = 8;
    let mut explicit = None;
    if flags & BASE_DATA_OFFSET != 0 {
        explicit = Some(u64_at(tfhd, at)?);
        at += 8;
    }
    let rest = at;
    if flags & SAMPLE_DESCRIPTION != 0 {
        at += 4;
    }
    if flags & DEFAULT_DURATION != 0 {
        at += 4;
    }
    let default_size = (flags & DEFAULT_SIZE != 0)
        .then(|| u32_at(tfhd, at))
        .transpose()?;
    let base: Option<i128> = match explicit {
        Some(b) => Some(i128::from(b) - i128::from(how.source_offset)),
        None if flags & DEFAULT_BASE_IS_MOOF != 0 || first => Some(moof_start as i128),
        None => previous_end,
    };

    let (keep, id) = match how.track {
        Some((from, to)) => (id == from, to),
        None => (true, id),
    };

    let mut new_tfhd = Vec::with_capacity(tfhd.len());
    let new_flags = version_flags & !BASE_DATA_OFFSET | DEFAULT_BASE_IS_MOOF;
    new_tfhd.extend_from_slice(&new_flags.to_be_bytes());
    new_tfhd.extend_from_slice(&id.to_be_bytes());
    new_tfhd.extend_from_slice(tfhd.get(rest..).ok_or_else(|| bad("a box is cut short"))?);

    let mut body = Vec::new();
    let mut patches = Vec::new();
    let mut end = base;
    let mut first_run = true;
    for b in &inside {
        match &b.kind {
            b"tfhd" => body.extend(boxed(*b"tfhd", &new_tfhd)?),
            b"trun" => {
                let trun = b.body;
                let version_flags = u32_at(trun, 0)?;
                let given = (version_flags & DATA_OFFSET != 0)
                    .then(|| u32_at(trun, 8))
                    .transpose()?;
                let data = match given {
                    Some(o) => base.map(|b| b + i128::from(o as i32)),
                    None if first_run => base,
                    None => end,
                };
                let length = run_length(trun, default_size)?;
                end = data.zip(length).map(|(d, l)| d + i128::from(l));
                let mut new = trun.to_vec();
                // The first run says where the data is; later ones only if they did.
                if first_run && given.is_none() {
                    let head = version_flags | DATA_OFFSET;
                    put_u32(&mut new, 0, head)?;
                    new.splice(8..8, [0; 4]);
                }
                if first_run || given.is_some() {
                    patches.push(Patch {
                        // header of the trun, then version/flags and count
                        at: body.len() + 16,
                        data: data.ok_or_else(|| bad("the place of the data is not known"))?,
                    });
                }
                body.extend(boxed(*b"trun", &new)?);
                first_run = false;
            }
            // Positions of encryption data; there is none here.
            b"saio" | b"saiz" => {}
            b"senc" => return Err(HlsError::Encrypted),
            _ => body.extend_from_slice(b.all),
        }
    }
    let bytes = boxed(*b"traf", &body)?;
    for p in &mut patches {
        p.at += 8;
    }
    Ok(Traf {
        bytes,
        patches,
        data_end: end,
        keep,
    })
}

/// A new `moof` for the data that follows the old one. `None`: nothing of it is kept.
/// `payload` is where the data is in the input piece.
fn rewrite_moof(
    moof: Mp4Box<'_>,
    payload: std::ops::Range<usize>,
    how: Rewrite,
    sequence: u32,
) -> Result<Option<Vec<u8>>, HlsError> {
    let mut mfhd = vec![0; 4];
    mfhd.extend_from_slice(&sequence.to_be_bytes());
    let mut body = boxed(*b"mfhd", &mfhd)?;
    let mut patches = Vec::new();
    let mut previous_end = None;
    let mut first = true;
    let mut any = false;
    for b in boxes(moof.body)? {
        match &b.kind {
            b"mfhd" => {}
            b"traf" => {
                let traf = rewrite_traf(b.body, how, moof.start, previous_end, first)?;
                first = false;
                previous_end = traf.data_end;
                if traf.keep {
                    any = true;
                    let at = body.len();
                    patches.extend(
                        traf.patches
                            .into_iter()
                            .map(|p| Patch { at: at + p.at, ..p }),
                    );
                    body.extend(traf.bytes);
                }
            }
            b"pssh" => {}
            _ => body.extend_from_slice(b.all),
        }
    }
    if !any {
        return Ok(None);
    }
    let mut out = boxed(*b"moof", &body)?;
    for p in patches {
        let inside = p.data >= payload.start as i128 && p.data <= payload.end as i128;
        let offset = p.data - payload.start as i128 + out.len() as i128;
        let offset = i32::try_from(offset)
            .ok()
            .filter(|_| inside)
            .ok_or_else(|| bad("a fragment points outside its data"))?;
        put_u32(&mut out, p.at + 8, offset as u32)?;
    }
    Ok(Some(out))
}

/// Where the parts of a whole fragmented MP4 file are, as far as its start tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileLayout {
    /// The initialisation section is everything before this.
    pub init_end: u64,
    /// The index of the fragments (`sidx`), if it comes before them.
    pub sidx: Option<std::ops::Range<usize>>,
}

/// Find the initialisation section and the index in the first bytes of a file.
pub fn file_layout(head: &[u8]) -> Result<FileLayout, HlsError> {
    let mut at = 0;
    let mut init_end = None;
    let mut sidx = None;
    // The last box may be cut off, so `boxes` does not do here.
    for _ in 0..MAX_BOXES {
        let Some(rest) = head.get(at..).filter(|r| r.len() >= 8) else {
            break;
        };
        let size = match u32_at(rest, 0)? {
            1 if rest.len() >= 16 => u64_at(rest, 8)?,
            n => u64::from(n),
        };
        let end = usize::try_from(size)
            .ok()
            .filter(|&s| s >= 8)
            .and_then(|s| at.checked_add(s))
            .filter(|&e| e <= head.len());
        match (&rest[4..8], end) {
            (b"moof" | b"mdat", _) | (_, None) => break,
            (b"moov", Some(end)) => init_end = Some(end as u64),
            (b"sidx", Some(end)) if sidx.is_none() => sidx = Some(at..end),
            _ => {}
        }
        at = end.unwrap_or(head.len());
    }
    Ok(FileLayout {
        init_end: init_end.ok_or_else(|| bad("the file does not begin like a video in pieces"))?,
        sidx,
    })
}

/// The pieces a segment index names, each with its playing time. `data` holds the
/// `sidx` box, and begins at byte `at` of the file.
pub fn sidx_pieces(data: &[u8], at: u64) -> Result<Vec<(ByteRange, f64)>, HlsError> {
    let sidx = find(&boxes(data)?, b"sidx").ok_or_else(|| bad("no sidx box"))?;
    let body = sidx.body;
    let timescale = u32_at(body, 8)?;
    if timescale == 0 {
        return Err(bad("a timescale of zero"));
    }
    let (first_offset, mut pos) = if version(body)? == 0 {
        (u64::from(u32_at(body, 16)?), 20)
    } else {
        (u64_at(body, 20)?, 28)
    };
    // Reserved, then the number of references.
    let count = u32_at(body, pos)? & 0xffff;
    pos += 4;
    let mut offset = at
        .checked_add((sidx.start + sidx.all.len()) as u64)
        .and_then(|o| o.checked_add(first_offset))
        .ok_or_else(|| bad("the index makes no sense"))?;
    let mut out = Vec::new();
    for _ in 0..count {
        let size = u32_at(body, pos)?;
        if size & 0x8000_0000 != 0 {
            return Err(HlsError::Unsupported(
                "its index is made of further indexes",
            ));
        }
        let len = u64::from(size);
        let seconds = f64::from(u32_at(body, pos + 4)?) / f64::from(timescale);
        let next = offset
            .checked_add(len)
            .filter(|_| len > 0)
            .ok_or_else(|| bad("the index makes no sense"))?;
        out.push((ByteRange { offset, len }, seconds));
        offset = next;
        pos += 12;
    }
    if out.is_empty() {
        return Err(bad("the index names no pieces"));
    }
    Ok(out)
}

/// Boxes that describe one piece on its own and would be wrong in a joined file.
pub(crate) fn dropped(kind: &[u8; 4]) -> bool {
    matches!(
        kind,
        b"styp" | b"sidx" | b"ssix" | b"emsg" | b"prft" | b"ftyp" | b"moov"
    )
}

/// Rewrite one piece: its fragments numbered from `*sequence` on (which is advanced),
/// data positions counted from each `moof`.
pub fn rewrite_fragment(
    piece: &[u8],
    how: Rewrite,
    sequence: &mut u32,
) -> Result<Vec<u8>, HlsError> {
    let list = boxes(piece)?;
    let mut out = Vec::with_capacity(piece.len() + 64);
    let mut fragments = 0;
    let mut i = 0;
    while i < list.len() {
        let b = list[i];
        i += 1;
        if b.kind != *b"moof" {
            if b.kind == *b"mdat" {
                return Err(bad("data without a fragment header"));
            }
            continue;
        }
        // Its data: everything up to the next fragment or piece header.
        let start = b.start + b.all.len();
        let mut end = start;
        let mut data = false;
        while let Some(next) = list.get(i) {
            if next.kind == *b"moof" || dropped(&next.kind) {
                break;
            }
            data |= next.kind == *b"mdat";
            end = next.start + next.all.len();
            i += 1;
        }
        if !data {
            return Err(bad("a fragment without data"));
        }
        fragments += 1;
        if let Some(moof) = rewrite_moof(b, start..end, how, *sequence)? {
            out.extend(moof);
            // A size of zero means "to the end", which is no longer true once joined.
            for d in boxes(&piece[start..end])? {
                if u32_at(d.all, 0)? == 0 {
                    out.extend(boxed(d.kind, d.body)?);
                } else {
                    out.extend_from_slice(d.all);
                }
            }
            *sequence = sequence.wrapping_add(1);
        }
    }
    if fragments == 0 {
        return Err(bad("a piece without a fragment"));
    }
    Ok(out)
}
