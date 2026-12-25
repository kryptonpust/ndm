//! Fast resume: skip the full hash check of a torrent's data when nothing
//! changed on disk since the torrent left the session.
//!
//! librqbit can restore a torrent's piece bitfield from a `<info-hash>.bitv`
//! file in its persistence folder, and then only spot-checks a few pieces. It
//! does not look at the files themselves, so on its own it would trust a
//! bitfield after the user edited, truncated or replaced data. We add the
//! missing guard: a fingerprint (size and modification time of every file)
//! taken at the moment the torrent left the session. The bitfield is kept only
//! when the files still match it exactly; otherwise it is deleted and librqbit
//! does the full check.
//!
//! A crash (or `kill -9`) leaves no fingerprint, because it is removed when the
//! torrent is added again: the next run checks everything. That is slower, and
//! on purpose: after a crash nothing vouches for the files.
//!
//! librqbit's own session list (`session.json`) is wiped at start so it never
//! restarts torrents behind the job queue's back; the daemon's database is the
//! only record of what should run.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// The folder librqbit writes bitfields into, plus our fingerprints.
pub(crate) struct ResumeStore {
    dir: PathBuf,
}

impl ResumeStore {
    /// Open (and tidy) the folder. Run before the librqbit session starts.
    pub(crate) fn open(dir: PathBuf) -> std::io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let store = Self { dir };
        store.tidy();
        Ok(store)
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    fn bitv(&self, hash: &str) -> PathBuf {
        self.dir.join(format!("{hash}.bitv"))
    }

    fn print(&self, hash: &str) -> PathBuf {
        self.dir.join(format!("{hash}.fp"))
    }

    /// Remove everything that must not survive a start: librqbit's session
    /// list and saved `.torrent` copies, and bitfields nothing vouches for.
    fn tidy(&self) {
        let Ok(rd) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let stem = name.rsplit_once('.').map(|(s, _)| s.to_string());
            let keep = match (name.rsplit_once('.').map(|(_, e)| e), stem) {
                (Some("bitv"), Some(s)) => self.print(&s).exists(),
                (Some("fp"), Some(s)) => self.bitv(&s).exists(),
                _ => false,
            };
            if !keep {
                let _ = fs::remove_file(path);
            }
        }
    }

    /// Called before a torrent is added. True when a saved bitfield matches
    /// the files on disk and was left in place for librqbit to load.
    pub(crate) fn prepare(&self, hash: &str, root: &Path, files: &[(String, u64)]) -> bool {
        let saved = fs::read_to_string(self.print(hash)).ok();
        // From here on a crash must not leave a fingerprint behind.
        let _ = fs::remove_file(self.print(hash));
        let ok = saved.is_some_and(|s| s == fingerprint(root, files)) && self.bitv(hash).exists();
        if !ok {
            let _ = fs::remove_file(self.bitv(hash));
        }
        ok
    }

    /// Called after a torrent has left the session: `bits` is its piece
    /// bitfield (one bit per piece, most significant bit first).
    pub(crate) fn save(&self, hash: &str, bits: &[u8], root: &Path, files: &[(String, u64)]) {
        let write = |path: &Path, data: &[u8]| -> std::io::Result<()> {
            let tmp = path.with_extension("tmp");
            let mut f = fs::File::create(&tmp)?;
            f.write_all(data)?;
            f.sync_all()?;
            fs::rename(&tmp, path)
        };
        // The fingerprint goes last: without it the bitfield is not trusted.
        let _ = fs::remove_file(self.print(hash));
        if write(&self.bitv(hash), bits).is_err()
            || write(&self.print(hash), fingerprint(root, files).as_bytes()).is_err()
        {
            self.forget(hash);
        }
    }

    /// Drop what is saved for a torrent.
    pub(crate) fn forget(&self, hash: &str) {
        forget_in(&self.dir, hash);
    }
}

/// Remove the bitfield and the fingerprint (it lists the file names) kept in `dir`.
pub(crate) fn forget_in(dir: &Path, hash: &str) {
    let _ = fs::remove_file(dir.join(format!("{hash}.fp")));
    let _ = fs::remove_file(dir.join(format!("{hash}.bitv")));
}

/// One line per file: size and modification time (ns) of what is on disk, or
/// `-` for a file that is not there. Equal text = equal files, as far as the
/// file system can tell.
pub(crate) fn fingerprint(root: &Path, files: &[(String, u64)]) -> String {
    let mut out = String::from("ndm-resume 1\n");
    for (path, size) in files {
        let stat = fs::metadata(root.join(path)).ok().map(|m| {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            (m.len(), mtime)
        });
        match stat {
            Some((len, mtime)) => out.push_str(&format!("{size}\t{len}\t{mtime}\t{path}\n")),
            None => out.push_str(&format!("{size}\t-\t-\t{path}\n")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_file_invalidates_the_saved_bitfield() {
        let dir = tempfile::tempdir().expect("tmp");
        let data = dir.path().join("data");
        fs::create_dir_all(&data).expect("mkdir");
        fs::write(data.join("a"), b"hello").expect("write");
        let files = vec![("a".to_string(), 5u64)];
        let store = ResumeStore::open(dir.path().join("resume")).expect("open");

        store.save("h", &[0xff], &data, &files);
        assert!(store.prepare("h", &data, &files), "unchanged files match");
        // the fingerprint is consumed: asking again (a crash in between) finds nothing
        assert!(!store.prepare("h", &data, &files));
        assert!(!store.bitv("h").exists());

        store.save("h", &[0xff], &data, &files);
        fs::write(data.join("a"), b"hellO").expect("edit");
        // same size, new mtime (make sure the clock moved on)
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        fs::File::options()
            .write(true)
            .open(data.join("a"))
            .expect("open")
            .set_modified(later)
            .expect("mtime");
        assert!(
            !store.prepare("h", &data, &files),
            "edited file: no fast resume"
        );
        assert!(!store.bitv("h").exists(), "and the bitfield is gone");
    }

    #[test]
    fn a_missing_or_resized_file_does_not_match() {
        let dir = tempfile::tempdir().expect("tmp");
        let data = dir.path().to_path_buf();
        let files = vec![("a".to_string(), 5u64)];
        assert_ne!(fingerprint(&data, &files), {
            fs::write(data.join("a"), b"12345").expect("write");
            fingerprint(&data, &files)
        });
        let store = ResumeStore::open(dir.path().join("r")).expect("open");
        store.save("h", &[1], &data, &files);
        fs::write(data.join("a"), b"1234567").expect("grow");
        assert!(!store.prepare("h", &data, &files));
    }

    #[test]
    fn start_up_drops_what_nothing_vouches_for() {
        let dir = tempfile::tempdir().expect("tmp");
        let r = dir.path().join("r");
        fs::create_dir_all(&r).expect("mkdir");
        fs::write(r.join("session.json"), b"{}").expect("w");
        fs::write(r.join("aa.bitv"), [1]).expect("w");
        fs::write(r.join("bb.bitv"), [1]).expect("w");
        fs::write(r.join("bb.fp"), b"x").expect("w");
        fs::write(r.join("cc.torrent"), b"x").expect("w");
        fs::write(r.join("dd.fp"), b"x").expect("w");
        let _ = ResumeStore::open(r.clone()).expect("open");
        let mut left: Vec<String> = fs::read_dir(&r)
            .expect("ls")
            .map(|e| e.expect("e").file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["bb.bitv", "bb.fp"]);
    }
}
