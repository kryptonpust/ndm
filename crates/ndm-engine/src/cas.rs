//! Content-addressed cache (architecture §4.5).
//!
//! ```text
//! <cache>/blobs/blake3/ab/cdef…   immutable, read-only
//! <cache>/tmp/<job>.part          in-flight (cache-on mode)
//! ```
//!
//! Materialisation (hard links are never used: editing the destination would
//! silently change the cache):
//!
//! | mode | what happens |
//! |---|---|
//! | cache **on**, or cache-only job | the finished part file is moved into `blobs/`; the destination is a reflink of the blob, or a full copy where reflinks are unsupported |
//! | cache **off**, reflink works | the part file is cloned into `blobs/` (shares extents, no extra space) and then renamed to the destination |
//! | cache **off**, no reflink | the part file is renamed to the destination and indexed *in place* (path + size + mtime) |
//!
//! The index lives in the `blobs` / `sources` tables of the store; this module
//! owns the files. A blob is registered in the index *before* the destination
//! is written, so a crash in between leaves a usable cache entry.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ndm_store::{BlobRecord, SourceRecord, Store};

use crate::hasher::Digests;

/// Whether finished downloads are kept as cache blobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheMode {
    /// Blob stays in the cache; the destination is a reflink or a copy.
    On,
    /// The file is moved to the destination and indexed in place (unless a
    /// reflink into the cache is free).
    Off,
}

/// Cache settings.
#[derive(Debug, Clone)]
pub struct CacheConfig {
    /// Cache root (`blobs/` and `tmp/` live below it).
    pub dir: PathBuf,
    /// Cache mode.
    pub mode: CacheMode,
    /// Evict least-recently-used blobs beyond this many bytes (after every
    /// ingest). `None` = unlimited, GC only on request.
    pub max_bytes: Option<u64>,
}

/// What a garbage-collection pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GcReport {
    /// Blobs evicted to meet the size budget.
    pub evicted: usize,
    /// Bytes freed by eviction.
    pub freed: u64,
    /// Index rows dropped because their file was gone or had changed.
    pub dropped_stale: usize,
    /// Unindexed files under `blobs/` that were removed.
    pub orphans_removed: usize,
}

/// Handle to the cache (cheap to clone).
#[derive(Clone)]
pub struct Cas {
    store: Store,
    cfg: CacheConfig,
}

/// Where a finished part file goes.
pub(crate) struct Placement<'a> {
    pub part: &'a Path,
    /// `None` = cache only.
    pub target: Option<&'a Path>,
    pub digests: &'a Digests,
    pub size: u64,
    /// Dedup-index row to record (its `blob_digest` is filled in here).
    pub source: Option<SourceRecord>,
    /// Test hook, see `EngineConfig::debug_materialise_delay`.
    pub pause: Duration,
}

impl Cas {
    pub(crate) fn new(store: Store, cfg: CacheConfig) -> Self {
        Self { store, cfg }
    }

    /// The configuration in effect.
    pub fn config(&self) -> &CacheConfig {
        &self.cfg
    }

    /// Directory for in-flight part files (same filesystem as `blobs/`).
    pub(crate) fn tmp_dir(&self) -> PathBuf {
        self.cfg.dir.join("tmp")
    }

    fn blobs_dir(&self) -> PathBuf {
        self.cfg.dir.join("blobs").join("blake3")
    }

    /// Where the blob with this BLAKE3 digest lives.
    pub fn blob_path(&self, blake3_hex: &str) -> PathBuf {
        let (a, b) = blake3_hex.split_at(2.min(blake3_hex.len()));
        self.blobs_dir().join(a).join(b)
    }

    /// The blob if it is indexed *and* still on disk as recorded (size, and
    /// mtime for in-place files). A stale row is dropped.
    pub(crate) fn valid(&self, rec: BlobRecord) -> Option<BlobRecord> {
        let ok = fs::metadata(&rec.path).is_ok_and(|m| {
            m.is_file()
                && m.len() == rec.size
                && (!rec.in_place || mtime_ms(&m).is_some() && mtime_ms(&m) == rec.mtime_ms)
        });
        if ok {
            Some(rec)
        } else {
            let _ = self.store.delete_blob(&rec.digest);
            None
        }
    }

    /// Valid blob by BLAKE3 digest.
    pub(crate) fn by_blake3(&self, hex: &str) -> Option<BlobRecord> {
        self.store
            .find_blob(hex)
            .ok()
            .flatten()
            .and_then(|r| self.valid(r))
    }

    /// Valid blob by SHA-256.
    pub(crate) fn by_sha256(&self, hex: &str) -> Option<BlobRecord> {
        self.store
            .find_blob_by_sha256(hex)
            .ok()
            .flatten()
            .and_then(|r| self.valid(r))
    }

    /// Place a finished part file according to the materialisation table.
    /// Returns the path the caller should report (destination, or the blob).
    pub(crate) fn place(&self, p: &Placement<'_>) -> io::Result<PathBuf> {
        let blake3 = &p.digests.blake3;
        let existing = self.by_blake3(blake3);
        let mut source = p.source.clone();
        if let Some(s) = &mut source {
            s.blob_digest = Some(blake3.clone());
        }
        let pause = || {
            if !p.pause.is_zero() {
                std::thread::sleep(p.pause);
            }
        };
        let result = match (p.target, self.cfg.mode) {
            (None, _) | (Some(_), CacheMode::On) => {
                let rec = match existing {
                    Some(r) => {
                        let _ = fs::remove_file(p.part);
                        self.store
                            .put_blob(&r, source.as_ref())
                            .map_err(io::Error::other)?;
                        r
                    }
                    None => {
                        let blob_path = self.blob_path(blake3);
                        move_into_cache(p.part, &blob_path)?;
                        let rec =
                            self.record(p, blob_path.to_string_lossy().into_owned(), false, None);
                        self.store
                            .put_blob(&rec, source.as_ref())
                            .map_err(io::Error::other)?;
                        rec
                    }
                };
                pause();
                match p.target {
                    Some(t) => {
                        self.copy_out(&rec, t)?;
                        t.to_path_buf()
                    }
                    None => PathBuf::from(&rec.path),
                }
            }
            (Some(t), CacheMode::Off) => {
                if let Some(parent) = t.parent() {
                    fs::create_dir_all(parent)?;
                }
                pause();
                if let Some(r) = existing {
                    // Already cached: the part file simply becomes the destination.
                    rename_unless_same(p.part, t)?;
                    self.store
                        .put_blob(&r, source.as_ref())
                        .map_err(io::Error::other)?;
                } else if let Some(blob_path) = self.try_reflink_into_cache(p.part, blake3) {
                    rename_unless_same(p.part, t)?;
                    let rec = self.record(p, blob_path.to_string_lossy().into_owned(), false, None);
                    self.store
                        .put_blob(&rec, source.as_ref())
                        .map_err(io::Error::other)?;
                } else {
                    rename_unless_same(p.part, t)?;
                    let abs = std::path::absolute(t)?;
                    let mtime = fs::metadata(&abs).ok().and_then(|m| mtime_ms(&m));
                    let rec = self.record(p, abs.to_string_lossy().into_owned(), true, mtime);
                    self.store
                        .put_blob(&rec, source.as_ref())
                        .map_err(io::Error::other)?;
                }
                t.to_path_buf()
            }
        };
        if let Some(max) = self.cfg.max_bytes
            && let Err(e) = self.gc(max)
        {
            tracing::warn!(error = %e, "cache GC failed");
        }
        Ok(result)
    }

    fn record(
        &self,
        p: &Placement<'_>,
        path: impl Into<String>,
        in_place: bool,
        mtime_ms: Option<i64>,
    ) -> BlobRecord {
        BlobRecord {
            digest: p.digests.blake3.clone(),
            sha256: Some(p.digests.sha256.clone()),
            size: p.size,
            path: path.into(),
            in_place,
            mtime_ms,
            refcount: 0,
            last_used_ms: ndm_store::now_ms(),
        }
    }

    /// Clone `part` into the cache with a reflink. `None` if the filesystem
    /// (or the cache being on another one) cannot do it, so nothing is left
    /// behind and the caller falls back to move-and-index.
    fn try_reflink_into_cache(&self, part: &Path, blake3: &str) -> Option<PathBuf> {
        let blob_path = self.blob_path(blake3);
        fs::create_dir_all(blob_path.parent()?).ok()?;
        let tmp = blob_path.with_extension("ndm-tmp");
        let _ = fs::remove_file(&tmp);
        if reflink_copy::reflink(part, &tmp).is_err() {
            let _ = fs::remove_file(&tmp);
            return None;
        }
        if sync_file(&tmp).is_err() || fs::rename(&tmp, &blob_path).is_err() {
            let _ = fs::remove_file(&tmp);
            return None;
        }
        make_read_only(&blob_path);
        Some(blob_path)
    }

    /// Write `rec` to `target`: reflink where possible, else a full copy, via
    /// a temp file and an atomic rename. The cache stays untouched.
    pub(crate) fn copy_out(&self, rec: &BlobRecord, target: &Path) -> io::Result<()> {
        let _ = self.store.blob_ref(&rec.digest, 1);
        let r = copy_atomic(Path::new(&rec.path), target);
        let _ = self.store.blob_ref(&rec.digest, -1);
        r?;
        // The copy may have lost the mark, or the cache is older than the marks.
        crate::origin::mark(&[target]);
        Ok(())
    }

    /// Evict least-recently-used cache-owned blobs until at most `max_bytes`
    /// remain; drop index rows whose files vanished or changed; remove
    /// unindexed files under `blobs/`. In-place entries are index rows only:
    /// the user's file is never deleted.
    pub fn gc(&self, max_bytes: u64) -> io::Result<GcReport> {
        self.gc_with(max_bytes, Duration::from_secs(3600))
    }

    /// [`Cas::gc`] with an explicit grace period before unindexed files count as orphans.
    pub fn gc_with(&self, max_bytes: u64, orphan_grace: Duration) -> io::Result<GcReport> {
        let mut report = GcReport::default();
        let blobs = self.store.list_blobs().map_err(io::Error::other)?;
        let mut live = Vec::new();
        for b in blobs {
            match self.valid(b.clone()) {
                Some(v) => live.push(v),
                None => report.dropped_stale += 1,
            }
        }
        let mut total: u64 = live.iter().filter(|b| !b.in_place).map(|b| b.size).sum();
        // `live` is least-recently-used first (store order).
        for b in live.iter().filter(|b| !b.in_place) {
            if total <= max_bytes {
                break;
            }
            if b.refcount > 0 {
                continue;
            }
            make_writable(Path::new(&b.path));
            match fs::remove_file(&b.path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            self.store
                .delete_blob(&b.digest)
                .map_err(io::Error::other)?;
            total = total.saturating_sub(b.size);
            report.evicted += 1;
            report.freed += b.size;
        }
        report.orphans_removed = self.sweep_orphans(orphan_grace)?;
        Ok(report)
    }

    fn sweep_orphans(&self, grace: Duration) -> io::Result<usize> {
        let known: std::collections::HashSet<String> = self
            .store
            .list_blobs()
            .map_err(io::Error::other)?
            .into_iter()
            .map(|b| b.path)
            .collect();
        let mut removed = 0;
        let Ok(top) = fs::read_dir(self.blobs_dir()) else {
            return Ok(0);
        };
        for sub in top.flatten() {
            let Ok(files) = fs::read_dir(sub.path()) else {
                continue;
            };
            for f in files.flatten() {
                let path = f.path();
                let old_enough = f
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| SystemTime::now().duration_since(t).ok())
                    .is_some_and(|age| age >= grace);
                if old_enough && !known.contains(&path.to_string_lossy().into_owned()) {
                    make_writable(&path);
                    if fs::remove_file(&path).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
        Ok(removed)
    }
}

/// `rename`, except that a file which is already at its destination (a
/// torrent's files are written in place) stays where it is.
fn rename_unless_same(from: &Path, to: &Path) -> io::Result<()> {
    if from == to {
        return Ok(());
    }
    fs::rename(from, to)
}

/// Move a finished part file to its blob path (rename; copy across filesystems).
fn move_into_cache(part: &Path, blob_path: &Path) -> io::Result<()> {
    if let Some(parent) = blob_path.parent() {
        fs::create_dir_all(parent)?;
    }
    // A leftover from an earlier crashed run has the same content address.
    if blob_path.exists() {
        make_writable(blob_path);
    }
    match fs::rename(part, blob_path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            let tmp = blob_path.with_extension("ndm-tmp");
            let _ = fs::remove_file(&tmp);
            fs::copy(part, &tmp)?;
            sync_file(&tmp)?;
            fs::rename(&tmp, blob_path)?;
            fs::remove_file(part)?;
        }
        Err(e) => return Err(e),
    }
    make_read_only(blob_path);
    sync_dir(blob_path.parent());
    Ok(())
}

/// Copy (reflink when possible) `src` to `target` through a temp file, then rename.
fn copy_atomic(src: &Path, target: &Path) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = target
        .file_name()
        .map_or_else(|| "out".into(), |n| n.to_string_lossy().into_owned());
    // A fixed name, not one with a pid: a run killed mid-copy leaves this file
    // behind, and the retry must overwrite it rather than leave a stray.
    let tmp = target.with_file_name(format!(".{name}.ndm-tmp"));
    let _ = fs::remove_file(&tmp);
    let res = (|| {
        reflink_copy::reflink_or_copy(src, &tmp)?;
        // `fs::copy` carries the blob's read-only bit over; the destination is the user's.
        make_writable(&tmp);
        sync_file(&tmp)?;
        fs::rename(&tmp, target)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    } else {
        sync_dir(target.parent());
    }
    res
}

/// Flush a finished file to disk. Windows does so only through a handle that may write;
/// elsewhere one that reads is enough, also for a file that is read-only.
pub(crate) fn sync_file(path: &Path) -> io::Result<()> {
    fs::OpenOptions::new()
        .read(true)
        .write(cfg!(windows))
        .open(path)?
        .sync_all()
}

fn sync_dir(dir: Option<&Path>) {
    #[cfg(unix)]
    if let Some(d) = dir
        && let Ok(f) = fs::File::open(d)
    {
        let _ = f.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(unix)]
fn make_read_only(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o444));
}

#[cfg(unix)]
fn make_writable(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o644));
}

#[cfg(not(unix))]
fn make_read_only(p: &Path) {
    if let Ok(m) = fs::metadata(p) {
        let mut perms = m.permissions();
        perms.set_readonly(true);
        let _ = fs::set_permissions(p, perms);
    }
}

#[cfg(not(unix))]
#[allow(clippy::permissions_set_readonly_false)]
fn make_writable(p: &Path) {
    if let Ok(m) = fs::metadata(p) {
        let mut perms = m.permissions();
        perms.set_readonly(false);
        let _ = fs::set_permissions(p, perms);
    }
}

/// Modification time in unix milliseconds.
pub(crate) fn mtime_ms(m: &fs::Metadata) -> Option<i64> {
    let d = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(d.as_millis()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digests(data: &[u8]) -> Digests {
        let mut h = crate::hasher::DualHasher::new();
        h.update(data);
        h.finish()
    }

    fn cas(mode: CacheMode, dir: &Path) -> Cas {
        Cas::new(
            Store::open_in_memory().expect("store"),
            CacheConfig {
                dir: dir.join("cache"),
                mode,
                max_bytes: None,
            },
        )
    }

    fn put(c: &Cas, dir: &Path, data: &[u8], target: Option<&Path>) -> PathBuf {
        let d = digests(data);
        let part = dir.join(format!("{}.part", &d.blake3[..8]));
        fs::write(&part, data).expect("part");
        c.place(&Placement {
            part: &part,
            target,
            digests: &d,
            size: data.len() as u64,
            source: None,
            pause: Duration::ZERO,
        })
        .expect("place")
    }

    #[test]
    fn cache_on_keeps_blob_read_only_and_destination_writable() {
        let dir = tempfile::tempdir().expect("tmp");
        let c = cas(CacheMode::On, dir.path());
        let dest = dir.path().join("out").join("a.bin");
        let got = put(&c, dir.path(), b"hello cache", Some(&dest));
        assert_eq!(got, dest);
        assert_eq!(fs::read(&dest).expect("read"), b"hello cache");
        let rec = c
            .by_blake3(&digests(b"hello cache").blake3)
            .expect("indexed");
        assert!(!rec.in_place);
        assert_eq!(fs::read(&rec.path).expect("blob"), b"hello cache");
        assert!(fs::metadata(&rec.path).expect("m").permissions().readonly());
        // Editing the destination must not change the cache (no hard links).
        assert!(!fs::metadata(&dest).expect("m").permissions().readonly());
        fs::write(&dest, b"edited").expect("edit");
        assert_eq!(fs::read(&rec.path).expect("blob"), b"hello cache");
        assert!(c.by_sha256(&digests(b"hello cache").sha256).is_some());
    }

    #[test]
    fn cache_off_without_reflink_moves_and_indexes_in_place() {
        let dir = tempfile::tempdir().expect("tmp");
        let c = cas(CacheMode::Off, dir.path());
        let dest = dir.path().join("a.bin");
        put(&c, dir.path(), b"in place", Some(&dest));
        let rec = c.by_blake3(&digests(b"in place").blake3).expect("indexed");
        // On filesystems with reflinks the blob is cache-owned instead; both are valid.
        if rec.in_place {
            assert_eq!(
                Path::new(&rec.path),
                std::path::absolute(&dest).expect("abs")
            );
            // A changed file is dropped from the index on the next lookup.
            std::thread::sleep(Duration::from_millis(20));
            fs::write(&dest, b"in plaCE").expect("edit");
            assert!(c.by_blake3(&digests(b"in place").blake3).is_none());
        }
    }

    #[test]
    fn a_temp_file_left_by_a_killed_copy_is_replaced_not_duplicated() {
        let dir = tempfile::tempdir().expect("tmp");
        let c = cas(CacheMode::On, dir.path());
        put(&c, dir.path(), b"payload", None);
        let rec = c.by_blake3(&digests(b"payload").blake3).expect("indexed");
        let out = dir.path().join("o").join("a.bin");
        fs::create_dir_all(out.parent().expect("p")).expect("mk");
        // What a SIGKILL in the middle of `copy_out` leaves behind.
        fs::write(out.with_file_name(".a.bin.ndm-tmp"), b"half").expect("stale");
        c.copy_out(&rec, &out).expect("copy");
        assert_eq!(fs::read(&out).expect("r"), b"payload");
        let names: Vec<_> = fs::read_dir(out.parent().expect("p"))
            .expect("ls")
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, ["a.bin"], "no stray temp file");
    }

    #[test]
    fn cache_only_and_dedup_second_copy() {
        let dir = tempfile::tempdir().expect("tmp");
        let c = cas(CacheMode::On, dir.path());
        let blob = put(&c, dir.path(), b"same bytes", None);
        assert!(blob.starts_with(dir.path().join("cache").join("blobs")));
        let rec = c
            .by_blake3(&digests(b"same bytes").blake3)
            .expect("indexed");
        let out = dir.path().join("copy");
        c.copy_out(&rec, &out).expect("copy");
        assert_eq!(fs::read(out).expect("r"), b"same bytes");
        // Placing identical content again keeps one blob and drops the part file.
        let again = put(&c, dir.path(), b"same bytes", None);
        assert_eq!(again, blob);
        assert_eq!(c.store.list_blobs().expect("l").len(), 1);
    }

    #[test]
    fn gc_evicts_lru_to_budget_and_spares_in_place_and_referenced() {
        let dir = tempfile::tempdir().expect("tmp");
        let c = cas(CacheMode::On, dir.path());
        let a = vec![1u8; 100];
        let b = vec![2u8; 100];
        let cc = vec![3u8; 100];
        put(&c, dir.path(), &a, None);
        std::thread::sleep(Duration::from_millis(3));
        put(&c, dir.path(), &b, None);
        std::thread::sleep(Duration::from_millis(3));
        put(&c, dir.path(), &cc, None);
        // Use `a` so that `b` is the least recently used.
        c.store
            .touch_blob(&digests(&a).blake3, None)
            .expect("touch");
        let r = c.gc_with(200, Duration::from_secs(3600)).expect("gc");
        assert_eq!(r.evicted, 1);
        assert!(c.by_blake3(&digests(&b).blake3).is_none());
        assert!(c.by_blake3(&digests(&a).blake3).is_some());
        assert!(!c.blob_path(&digests(&b).blake3).exists());
        // A referenced blob is skipped even over budget.
        c.store.blob_ref(&digests(&a).blake3, 1).expect("ref");
        c.store.blob_ref(&digests(&cc).blake3, 1).expect("ref");
        let r = c.gc_with(0, Duration::from_secs(3600)).expect("gc");
        assert_eq!(r.evicted, 0);
        c.store.reset_blob_refs().expect("reset");
        let r = c.gc_with(0, Duration::from_secs(3600)).expect("gc");
        assert_eq!(r.evicted, 2);
    }

    #[test]
    fn gc_removes_orphans_after_grace_and_never_touches_in_place_files() {
        let dir = tempfile::tempdir().expect("tmp");
        let c = cas(CacheMode::On, dir.path());
        let orphan = c.blob_path(&"ab".repeat(32));
        fs::create_dir_all(orphan.parent().expect("p")).expect("mk");
        fs::write(&orphan, b"orphan").expect("w");
        assert_eq!(
            c.gc_with(u64::MAX, Duration::from_secs(3600))
                .expect("gc")
                .orphans_removed,
            0
        );
        assert_eq!(
            c.gc_with(u64::MAX, Duration::ZERO)
                .expect("gc")
                .orphans_removed,
            1
        );
        assert!(!orphan.exists());

        let user_file = dir.path().join("mine.bin");
        fs::write(&user_file, b"user data").expect("w");
        let d = digests(b"user data");
        let mtime = fs::metadata(&user_file).ok().and_then(|m| mtime_ms(&m));
        c.store
            .put_blob(
                &BlobRecord {
                    digest: d.blake3.clone(),
                    sha256: Some(d.sha256.clone()),
                    size: 9,
                    path: user_file.to_string_lossy().into_owned(),
                    in_place: true,
                    mtime_ms: mtime,
                    refcount: 0,
                    last_used_ms: 0,
                },
                None,
            )
            .expect("put");
        c.gc_with(0, Duration::ZERO).expect("gc");
        assert!(user_file.exists(), "GC must never delete a user file");
        assert!(c.by_blake3(&d.blake3).is_some());
    }
}
