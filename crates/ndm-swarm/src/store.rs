//! Where pieces are kept. All calls block.
//!
//! - A **target** writes them at their place in a `.part` file. A journal beside it
//!   (`<part>.swarm`) records the manifest and the signed hash of each piece. After a
//!   restart every recorded piece is read back and hashed again, so neither the order
//!   in which the system wrote things to disk nor a damaged file can do harm.
//! - A **helper** keeps each piece as a file in a temporary directory, which is removed
//!   when the store is dropped.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use bytes::Bytes;
use ndm_engine::fileio::{preallocate, read_exact_at, write_all_at};
use sha2::{Digest, Sha256};

use crate::id::DeviceId;
use crate::id::Identity;
use crate::manifest::{MAX_MANIFEST, SignedManifest};
use crate::message::{Reader, SignedPiece, Writer};
use crate::piece::{MAX_PIECES, PieceGrid, PieceHash};

const MAGIC: &[u8; 8] = b"NDMSWRM1";
const TEMP_PREFIX: &str = "ndm-swarm-";
/// Kind, piece, check value.
const RECORD: usize = 1 + SignedPiece::LEN + 4;
const HOLDS: u8 = 1;
const LOST: u8 = 0;
/// The first bytes of a piece: `hash` is their plain BLAKE3, `signature` starts with their
/// number.
const BEGUN: u8 = 2;

/// The pieces a device holds.
pub(crate) enum Store {
    Target {
        grid: PieceGrid,
        part: PathBuf,
        file: File,
        journal: Mutex<File>,
    },
    Temp {
        dir: PathBuf,
    },
}

fn journal_path(part: &Path) -> PathBuf {
    let mut name = OsString::from(part);
    name.push(".swarm");
    name.into()
}

fn header(m: &SignedManifest) -> Bytes {
    let mut w = Writer::default();
    w.raw(MAGIC);
    w.bytes32(m.encoded());
    w.finish()
}

fn record(kind: u8, p: &SignedPiece) -> Bytes {
    let mut w = Writer::default();
    w.u8(kind);
    p.write(&mut w);
    let body = w.finish();
    let mut w = Writer::default();
    w.raw(&body);
    w.raw(&blake3::hash(&body).as_bytes()[..4]);
    w.finish()
}

/// Manifest and records of a journal; the records stop at the first damaged one.
fn read_journal(part: &Path) -> Option<(Bytes, Vec<(u8, SignedPiece)>)> {
    let limit = (MAX_MANIFEST + 2 * RECORD * MAX_PIECES as usize) as u64;
    let mut raw = Vec::new();
    File::open(journal_path(part))
        .ok()?
        .take(limit)
        .read_to_end(&mut raw)
        .ok()?;
    let mut r = Reader::new(raw.into());
    if &r.array::<8>().ok()? != MAGIC {
        return None;
    }
    let manifest = r.bytes32(MAX_MANIFEST).ok()?;
    let rest = r.rest();
    let records = rest
        .as_chunks::<RECORD>()
        .0
        .iter()
        .map_while(|c| {
            let (body, check) = c.split_at(RECORD - 4);
            if blake3::hash(body).as_bytes()[..4] != *check {
                return None;
            }
            let mut r = Reader::new(Bytes::copy_from_slice(body));
            Some((r.u8().ok()?, SignedPiece::read(&mut r).ok()?))
        })
        .collect();
    Some((manifest, records))
}

/// The manifest of the unfinished cooperative download that writes to `part`. Join its
/// swarm again (or start it again alone) with this one to go on where it stopped.
pub fn saved_manifest(part: &Path, me: &dyn Identity) -> Option<SignedManifest> {
    SignedManifest::decode(read_journal(part)?.0, me).ok()
}

/// The parts of the file that are in `part`, for going on without a swarm: the journal is
/// removed. To be called right after [`crate::run`] ended with
/// [`Cancelled`](crate::SwarmError::Cancelled), which has written everything it had.
pub fn salvage(part: &Path) -> Vec<Range<u64>> {
    let out = held(part);
    let _ = fs::remove_file(journal_path(part));
    out
}

/// The parts of the file that are in `part` according to its journal.
pub fn held(part: &Path) -> Vec<Range<u64>> {
    let mut out: Vec<Range<u64>> = Vec::new();
    if let Some((m, records)) = read_journal(part)
        && let Some(grid) = SignedManifest::peek(m).map(|m| *m.grid())
    {
        for (kind, p) in latest(&grid, records) {
            let r = grid.range(p.piece);
            let end = if kind == HOLDS {
                r.end
            } else {
                r.end.min(r.start + begun_len(&p))
            };
            match out.last_mut() {
                Some(l) if l.end == r.start => l.end = end,
                _ if end > r.start => out.push(r.start..end),
                _ => {}
            }
        }
    }
    out
}

/// The parts of the file that are in `part` according to its journal and still have the
/// hashes written there, for going on without a swarm after one that did not end by itself
/// (it failed, or its process was killed): the journal is removed.
pub fn reclaim(part: &Path) -> Vec<Range<u64>> {
    let check = || -> Option<Vec<Range<u64>>> {
        let (m, records) = read_journal(part)?;
        let grid = *SignedManifest::peek(m)?.grid();
        let file = File::open(part).ok()?;
        let mut out: Vec<Range<u64>> = Vec::new();
        let mut buf = Vec::new();
        for (kind, p) in latest(&grid, records) {
            let at = grid.range(p.piece).start;
            let len = if kind == HOLDS {
                grid.piece_len(p.piece)
            } else {
                begun_len(&p).min(grid.piece_len(p.piece))
            };
            buf.resize(len as usize, 0);
            let good = len > 0
                && read_exact_at(&file, &mut buf, at).is_ok()
                && if kind == HOLDS {
                    grid.hash(p.piece, &buf) == p.hash
                } else {
                    *blake3::hash(&buf).as_bytes() == p.hash.0
                };
            if !good {
                continue;
            }
            match out.last_mut() {
                Some(l) if l.end == at => l.end = at + len,
                _ => out.push(at..at + len),
            }
        }
        Some(out)
    };
    let out = check().unwrap_or_default();
    let _ = fs::remove_file(journal_path(part));
    out
}

/// The last record of each piece that is here in full or in part, by piece.
fn latest(grid: &PieceGrid, records: Vec<(u8, SignedPiece)>) -> Vec<(u8, SignedPiece)> {
    let mut last = vec![None; grid.count() as usize];
    for (kind, p) in records {
        if let Some(slot) = last.get_mut(p.piece as usize) {
            *slot = (kind != LOST).then_some((kind, p));
        }
    }
    last.into_iter().flatten().collect()
}

fn begun_len(p: &SignedPiece) -> u64 {
    let mut n = [0; 4];
    n.copy_from_slice(&p.signature[..4]);
    u64::from(u32::from_le_bytes(n))
}

fn begun(piece: u32, data: &[u8]) -> SignedPiece {
    let mut signature = [0; 64];
    let n = u32::try_from(data.len()).unwrap_or(0);
    signature[..4].copy_from_slice(&n.to_le_bytes());
    SignedPiece {
        piece,
        hash: PieceHash(*blake3::hash(data).as_bytes()),
        origin: DeviceId([0; 16]),
        signature,
    }
}

/// Add to `found` the pieces that lie wholly inside `have`.
fn adopt(
    file: &File,
    m: &SignedManifest,
    me: &dyn Identity,
    have: &[Range<u64>],
    stop: &dyn Fn() -> bool,
    found: &mut Found,
) -> io::Result<()> {
    let grid = *m.manifest().grid();
    if have.is_empty() || file.metadata()?.len() != grid.size() {
        return Ok(());
    }
    let mut sorted = have.to_vec();
    sorted.sort_by_key(|r| r.start);
    // Ranges that touch are one: a piece may lie across two of them.
    let mut whole: Vec<Range<u64>> = Vec::new();
    for r in sorted {
        match whole.last_mut() {
            Some(l) if r.start <= l.end => l.end = l.end.max(r.end),
            _ => whole.push(r),
        }
    }
    let mut got = vec![false; grid.count() as usize];
    for p in &found.pieces {
        got[p.piece as usize] = true;
    }
    let mut buf = Vec::new();
    for piece in 0..grid.count() {
        let at = grid.range(piece);
        let there = whole.iter().any(|r| r.start <= at.start && at.end <= r.end);
        if !there || got[piece as usize] {
            continue;
        }
        if stop() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        buf.resize(grid.piece_len(piece) as usize, 0);
        read_exact_at(file, &mut buf, at.start)?;
        // One that cannot be signed is fetched again.
        if let Some(p) = SignedPiece::sign(me, &m.id(), piece, grid.hash(piece, &buf)) {
            found.begun.retain(|(b, _)| *b != piece);
            found.pieces.push(p);
        }
    }
    Ok(())
}

/// What an opened `.part` file has.
#[derive(Default)]
pub(crate) struct Found {
    pub pieces: Vec<SignedPiece>,
    /// The first bytes of other pieces.
    pub begun: Vec<(u32, Vec<u8>)>,
}

/// Remove what helpers left in `root` when they were killed. Call it when no swarm
/// runs yet, with the directory given as [`crate::Place::Temp`].
pub fn remove_leftovers(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for e in entries.flatten() {
        if e.file_name().to_string_lossy().starts_with(TEMP_PREFIX)
            && e.file_type().is_ok_and(|t| t.is_dir())
            && let Err(err) = fs::remove_dir_all(e.path())
        {
            tracing::warn!(%err, "cannot remove old temporary pieces");
        }
    }
}

impl Store {
    /// Open (or go on with) the `.part` file; also gives the pieces that are in it.
    ///
    /// `have` names parts of the file that were written without a journal (by a download
    /// that began alone). The pieces wholly inside them are hashed as they are on disk and
    /// signed, like pieces fetched here; the others are fetched again. When `stop` says so
    /// during that, it ends with [`io::ErrorKind::Interrupted`] and nothing has changed.
    pub(crate) fn target(
        part: &Path,
        m: &SignedManifest,
        me: &dyn Identity,
        have: &[Range<u64>],
        stop: &dyn Fn() -> bool,
    ) -> io::Result<(Self, Found)> {
        let grid = *m.manifest().grid();
        let old = read_journal(part)
            .filter(|(old, _)| old == m.encoded())
            .map(|(_, r)| r)
            .unwrap_or_default();
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(part)?;
        let mut found = Found::default();
        if !old.is_empty() && file.metadata()?.len() == grid.size() {
            let mut buf = Vec::new();
            for (kind, p) in latest(&grid, old) {
                let len = if kind == HOLDS {
                    grid.piece_len(p.piece)
                } else {
                    begun_len(&p).min(grid.piece_len(p.piece))
                };
                buf.resize(len as usize, 0);
                read_exact_at(&file, &mut buf, grid.range(p.piece).start)?;
                if kind == HOLDS {
                    if grid.hash(p.piece, &buf) == p.hash && p.verify(me, &m.id()) {
                        found.pieces.push(p);
                    }
                } else if len > 0 && *blake3::hash(&buf).as_bytes() == p.hash.0 {
                    found.begun.push((p.piece, buf.clone()));
                }
            }
        }
        adopt(&file, m, me, have, stop, &mut found)?;
        if file.metadata()?.len() != grid.size() {
            file.set_len(0)?;
            preallocate(&file, grid.size())?;
        }
        // Start the journal afresh with what was found good.
        let path = journal_path(part);
        let new = path.with_extension("swarm-new");
        let mut journal = File::create(&new)?;
        journal.write_all(&header(m))?;
        for p in &found.pieces {
            journal.write_all(&record(HOLDS, p))?;
        }
        for (p, data) in &found.begun {
            journal.write_all(&record(BEGUN, &begun(*p, data)))?;
        }
        journal.sync_data()?;
        drop(journal);
        fs::rename(&new, &path)?;
        let journal = Mutex::new(OpenOptions::new().append(true).open(&path)?);
        Ok((
            Self::Target {
                grid,
                part: part.to_owned(),
                file,
                journal,
            },
            found,
        ))
    }

    /// A new temporary directory under `root`.
    pub(crate) fn temp(root: &Path, m: &SignedManifest) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        // A run of its own: an earlier one for the same file may still be cleaning up.
        let mut own = [0; 8];
        getrandom::fill(&mut own).map_err(io::Error::other)?;
        let dir = root.join(format!("{TEMP_PREFIX}{}-{}", m.id(), hex::encode(own)));
        #[cfg_attr(not(unix), expect(unused_mut))]
        let mut b = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&dir)?;
        Ok(Self::Temp { dir })
    }

    fn temp_file(dir: &Path, piece: u32) -> PathBuf {
        dir.join(piece.to_string())
    }

    /// Keep a piece whose hash has been checked.
    pub(crate) fn write(&self, p: &SignedPiece, data: &[u8]) -> io::Result<()> {
        match self {
            Self::Target {
                grid,
                file,
                journal,
                ..
            } => {
                write_all_at(file, data, grid.range(p.piece).start)?;
                let mut j = journal.lock().unwrap_or_else(PoisonError::into_inner);
                j.write_all(&record(HOLDS, p))
            }
            Self::Temp { dir } => fs::write(Self::temp_file(dir, p.piece), data),
        }
    }

    /// Keep the first bytes of a piece for later (targets only).
    pub(crate) fn keep_begun(&self, piece: u32, data: &[u8]) -> io::Result<()> {
        if let Self::Target {
            grid,
            file,
            journal,
            ..
        } = self
        {
            write_all_at(file, data, grid.range(piece).start)?;
            let mut j = journal.lock().unwrap_or_else(PoisonError::into_inner);
            j.write_all(&record(BEGUN, &begun(piece, data)))?;
        }
        Ok(())
    }

    /// Part of a piece this device holds.
    pub(crate) fn read(&self, piece: u32, offset: u64, len: usize) -> io::Result<Bytes> {
        let mut buf = vec![0; len];
        match self {
            Self::Target { grid, file, .. } => {
                read_exact_at(file, &mut buf, grid.range(piece).start + offset)?;
            }
            Self::Temp { dir } => {
                read_exact_at(&File::open(Self::temp_file(dir, piece))?, &mut buf, offset)?;
            }
        }
        Ok(buf.into())
    }

    /// No longer hold a piece.
    pub(crate) fn remove(&self, p: &SignedPiece) -> io::Result<()> {
        match self {
            Self::Target { journal, .. } => {
                let mut j = journal.lock().unwrap_or_else(PoisonError::into_inner);
                j.write_all(&record(LOST, p))
            }
            Self::Temp { dir } => fs::remove_file(Self::temp_file(dir, p.piece)),
        }
    }

    /// SHA-256 of the finished file.
    pub(crate) fn sha256(&self) -> io::Result<[u8; 32]> {
        let Self::Target { grid, file, .. } = self else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        let mut h = Sha256::new();
        let mut buf = vec![0; 1 << 20];
        let mut at = 0;
        while at < grid.size() {
            let n = buf.len().min((grid.size() - at) as usize);
            read_exact_at(file, &mut buf[..n], at)?;
            h.update(&buf[..n]);
            at += n as u64;
        }
        Ok(h.finalize().into())
    }

    /// The file is complete and correct: write it out and forget the journal.
    pub(crate) fn complete(&self) -> io::Result<()> {
        if let Self::Target { part, file, .. } = self {
            file.sync_data()?;
            fs::remove_file(journal_path(part))?;
        }
        Ok(())
    }

    /// The file must not be used: remove it.
    pub(crate) fn discard(&self) {
        if let Self::Target { part, .. } = self {
            for p in [part, &journal_path(part)] {
                if let Err(err) = fs::remove_file(p)
                    && err.kind() != io::ErrorKind::NotFound
                {
                    tracing::warn!(%err, "cannot remove an unusable partial file");
                }
            }
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if let Self::Temp { dir } = self
            && let Err(err) = fs::remove_dir_all(dir)
        {
            tracing::warn!(%err, "cannot remove temporary pieces");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{Manifest, Source};
    use crate::mem::Keys;

    fn setup() -> (Keys, SignedManifest, Vec<u8>) {
        let key = Keys::group(&[[1; 32]]).remove(0);
        let data: Vec<u8> = (0..3500u32).map(|i| (i % 251) as u8).collect();
        let url = "https://example.org/f".parse().expect("url");
        let source = Source::new(url, 3500, Some("e".into()), None).expect("source");
        let m = Manifest::new(source, 1024, None, vec![key.id()], key.id())
            .and_then(|m| m.sign(&key))
            .expect("manifest");
        (key, m, data)
    }

    fn open(part: &Path, m: &SignedManifest, key: &Keys) -> (Store, Found) {
        Store::target(part, m, key, &[], &|| false).expect("open")
    }

    fn piece<'a>(
        key: &Keys,
        m: &SignedManifest,
        data: &'a [u8],
        i: u32,
    ) -> (SignedPiece, &'a [u8]) {
        let r = m.manifest().grid().range(i);
        let d = &data[r.start as usize..r.end as usize];
        let hash = m.manifest().grid().hash(i, d);
        (SignedPiece::sign(key, &m.id(), i, hash).expect("sign"), d)
    }

    #[test]
    fn a_target_resumes_with_what_is_really_there() {
        let (key, m, data) = setup();
        let tmp = tempfile::tempdir().expect("tmp");
        let part = tmp.path().join("f.part");
        {
            let (s, had) = open(&part, &m, &key);
            assert!(had.pieces.is_empty() && had.begun.is_empty());
            for i in 0..4 {
                let (p, d) = piece(&key, &m, &data, i);
                s.write(&p, d).expect("write");
            }
            s.remove(&piece(&key, &m, &data, 3).0).expect("remove");
            s.keep_begun(3, &data[3072..3172]).expect("begun");
        }
        assert_eq!(saved_manifest(&part, &key), Some(m.clone()));
        // Piece 1 is damaged on disk, and a record was only half written.
        let f = OpenOptions::new().write(true).open(&part).expect("part");
        write_all_at(&f, b"x", 1500).expect("damage");
        let mut j = OpenOptions::new()
            .append(true)
            .open(journal_path(&part))
            .expect("journal");
        j.write_all(&[1; 50]).expect("torn");
        let (s, had) = open(&part, &m, &key);
        let whole: Vec<_> = had.pieces.iter().map(|p| p.piece).collect();
        assert_eq!(whole, [0, 2]);
        assert_eq!(had.begun, [(3, data[3072..3172].to_vec())]);
        assert_eq!(s.read(2, 10, 5).expect("read"), data[2058..2063]);
        for i in [1, 3] {
            let (p, d) = piece(&key, &m, &data, i);
            s.write(&p, d).expect("write");
        }
        let expect: [u8; 32] = Sha256::digest(&data).into();
        assert_eq!(s.sha256().expect("sha"), expect);
        s.complete().expect("complete");
        assert!(saved_manifest(&part, &key).is_none());
        assert_eq!(fs::read(&part).expect("read"), data);
    }

    #[test]
    fn another_swarm_starts_from_nothing() {
        let (key, m, data) = setup();
        let tmp = tempfile::tempdir().expect("tmp");
        let part = tmp.path().join("f.part");
        let (s, _) = open(&part, &m, &key);
        let (p, d) = piece(&key, &m, &data, 0);
        s.write(&p, d).expect("write");
        let (_, other, _) = setup();
        assert_ne!(other.id(), m.id());
        assert!(open(&part, &other, &key).1.pieces.is_empty());
    }

    #[test]
    fn what_is_there_can_be_used_without_a_swarm() {
        let (key, m, data) = setup();
        let tmp = tempfile::tempdir().expect("tmp");
        let part = tmp.path().join("f.part");
        let (s, _) = open(&part, &m, &key);
        for i in [0, 1, 3] {
            let (p, d) = piece(&key, &m, &data, i);
            s.write(&p, d).expect("write");
        }
        s.keep_begun(2, &data[2048..2050]).expect("begun");
        s.remove(&piece(&key, &m, &data, 0).0).expect("remove");
        assert_eq!(salvage(&part), [1024..2050, 3072..3500]);
        assert!(saved_manifest(&part, &key).is_none());
        assert!(salvage(&part).is_empty());
    }

    #[test]
    fn what_a_download_alone_wrote_is_taken_over() {
        let (key, m, data) = setup();
        let tmp = tempfile::tempdir().expect("tmp");
        let part = tmp.path().join("f.part");
        fs::write(&part, &data).expect("part");
        // Piece 1 lies across two ranges; 0 and 3 are there only in part.
        let have = [1500..3100, 10..1500];
        let stopped = Store::target(&part, &m, &key, &have, &|| true);
        assert!(stopped.is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
        assert!(saved_manifest(&part, &key).is_none());
        let (_, had) = Store::target(&part, &m, &key, &have, &|| false).expect("open");
        let whole: Vec<_> = had.pieces.iter().map(|p| p.piece).collect();
        assert_eq!(whole, [1, 2]);
        assert!(had.pieces.iter().all(|p| p.verify(&key, &m.id())));
        assert_eq!(held(&part).first(), Some(&(1024..3072)));
        // From now on they are like any others.
        let (_, had) = open(&part, &m, &key);
        assert_eq!(had.pieces.len(), 2);
    }

    #[test]
    fn what_a_broken_off_swarm_left_is_checked() {
        let (key, m, data) = setup();
        let tmp = tempfile::tempdir().expect("tmp");
        let part = tmp.path().join("f.part");
        let (s, _) = open(&part, &m, &key);
        for i in [0, 1] {
            let (p, d) = piece(&key, &m, &data, i);
            s.write(&p, d).expect("write");
        }
        s.keep_begun(2, &data[2048..2050]).expect("begun");
        // The record is there, the data is not.
        let f = OpenOptions::new().write(true).open(&part).expect("part");
        write_all_at(&f, b"x", 10).expect("damage");
        assert_eq!(reclaim(&part).first(), Some(&(1024..2050)));
        assert!(saved_manifest(&part, &key).is_none());
    }

    #[test]
    fn helpers_leave_nothing_behind() {
        let (key, m, data) = setup();
        let tmp = tempfile::tempdir().expect("tmp");
        let count = || fs::read_dir(tmp.path()).expect("dir").count();
        let s = Store::temp(tmp.path(), &m).expect("temp");
        let (p, d) = piece(&key, &m, &data, 3);
        s.write(&p, d).expect("write");
        assert_eq!(s.read(3, 0, d.len()).expect("read"), d);
        s.remove(&p).expect("remove");
        assert!(s.read(3, 0, 1).is_err());
        assert_eq!(count(), 1);
        drop(s);
        assert_eq!(count(), 0);
        // Killed: nothing ran `drop`.
        std::mem::forget(Store::temp(tmp.path(), &m).expect("temp"));
        fs::write(tmp.path().join("other"), "x").expect("other");
        remove_leftovers(tmp.path());
        assert_eq!(count(), 1);
    }
}
