//! What of a download may be removed. A torrent writes several files into a folder that may
//! hold other things too: only its own files go, a folder only once it is empty, and no
//! symlink is ever followed out of the torrent's folder.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use ndm_types::{Destination, JobId, Receipt};

use super::{JobRecord, JobService};

/// Files that must stay: blobs that the cache owns and what other jobs have finished.
pub(super) struct Protected {
    blobs: Option<PathBuf>,
    /// `None` when the jobs cannot be read: then everything stays.
    files: Option<HashSet<PathBuf>>,
}

impl Protected {
    pub(super) fn covers(&self, file: &Path) -> bool {
        self.blobs.as_ref().is_some_and(|b| file.starts_with(b))
            || self.files.as_ref().is_none_or(|f| f.contains(file))
    }
}

/// Where a torrent job's files are.
pub(super) struct TorrentFiles {
    root: PathBuf,
    /// `root` was made for this torrent; otherwise it is the folder the person chose.
    own_root: bool,
    /// The paths of all its files, inside `root`.
    files: Vec<PathBuf>,
    /// The folder around a cache-only job's files.
    scratch: Option<PathBuf>,
}

impl TorrentFiles {
    /// The files and folders in here that are the torrent's and may go.
    pub(super) fn mine(&self, keep: &Protected) -> Vec<PathBuf> {
        if !self.reachable() {
            return Vec::new();
        }
        self.files
            .iter()
            .filter(|f| plain(&self.root, f, fs::Metadata::is_file))
            .map(|f| self.root.join(f))
            .filter(|f| !keep.covers(f))
            .collect()
    }

    /// Whether any of its files is still there.
    pub(super) fn any_there(&self) -> bool {
        self.files
            .iter()
            .any(|f| fs::symlink_metadata(self.root.join(f)).is_ok())
    }

    /// A folder of its own that has been swapped for a link is somebody else's.
    fn reachable(&self) -> bool {
        !self.own_root || fs::symlink_metadata(&self.root).is_ok_and(|m| m.is_dir())
    }

    fn folders(&self) -> BTreeSet<PathBuf> {
        self.files
            .iter()
            .flat_map(|f| f.ancestors().skip(1))
            .filter(|d| !d.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .collect()
    }

    /// The torrent's own folder, if it holds nothing but `mine` and can go as a whole.
    pub(super) fn whole_folder(&self, mine: &[PathBuf]) -> Option<&Path> {
        let mine: HashSet<&Path> = mine.iter().map(PathBuf::as_path).collect();
        let folders: HashSet<PathBuf> = self.folders().iter().map(|d| self.root.join(d)).collect();
        (self.own_root && !mine.is_empty() && holds_only(&self.root, &mine, &folders))
            .then_some(&self.root)
            .map(PathBuf::as_path)
    }

    /// Remove the folders that are now empty, deepest first.
    pub(super) fn prune(&self) {
        if !self.reachable() {
            return;
        }
        // In this order a folder comes before the folders in it.
        for d in self.folders().iter().rev() {
            if plain(&self.root, d, fs::Metadata::is_dir) {
                let _ = fs::remove_dir(self.root.join(d));
            }
        }
        if self.own_root {
            let _ = fs::remove_dir(&self.root);
        }
        if let Some(s) = &self.scratch {
            let _ = fs::remove_dir(s);
        }
    }
}

/// Whether `rel` below `root` is a `kind` of thing, reached without passing a link.
fn plain(root: &Path, rel: &Path, kind: fn(&fs::Metadata) -> bool) -> bool {
    let mut at = root.to_path_buf();
    let mut parts = rel.components().peekable();
    while let Some(part) = parts.next() {
        if !matches!(part, Component::Normal(_)) {
            return false;
        }
        at.push(part);
        let Ok(m) = fs::symlink_metadata(&at) else {
            return false;
        };
        if parts.peek().is_none() {
            return kind(&m);
        }
        if !m.is_dir() {
            return false;
        }
    }
    false
}

fn holds_only(dir: &Path, files: &HashSet<&Path>, folders: &HashSet<PathBuf>) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.into_iter().all(|e| {
        let Ok((path, kind)) = e.and_then(|e| Ok((e.path(), e.file_type()?))) else {
            return false;
        };
        if kind.is_dir() {
            folders.contains(&path) && holds_only(&path, files, folders)
        } else {
            kind.is_file() && files.contains(path.as_path())
        }
    })
}

/// Delete files, going on past those that are already gone.
pub(super) fn delete_files(files: &[PathBuf]) -> Result<(), (PathBuf, io::Error)> {
    for f in files {
        match fs::remove_file(f) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err((f.clone(), e)),
        }
    }
    Ok(())
}

impl JobService {
    /// What must not be deleted on behalf of job `id`.
    pub(super) fn protected(&self, id: JobId) -> Protected {
        let store = &self.inner.store;
        let blobs = self
            .inner
            .engine
            .cache()
            .map(|c| c.config().dir.join("blobs"));
        let files = store.list_jobs().ok().map(|jobs| {
            jobs.iter()
                .filter(|j| j.id != id)
                // A finished torrent that was started again keeps its receipt.
                .filter_map(|j| store.get_receipt(j.id).ok().flatten())
                .flat_map(|r| {
                    let in_it = r.torrent.into_iter().flat_map(|t| t.files);
                    in_it
                        .map(|f| PathBuf::from(f.disk_path))
                        .chain([r.path])
                        .collect::<Vec<_>>()
                })
                .collect()
        });
        Protected { blobs, files }
    }

    /// Where the files of a torrent job are, from what is saved of it or its receipt.
    /// `None` when it never got a place.
    pub(super) fn torrent_files(
        &self,
        job: &JobRecord,
        receipt: Option<&Receipt>,
    ) -> Option<TorrentFiles> {
        let root = job.resolved.as_ref()?.part_path.clone();
        if !root.is_absolute() {
            return None;
        }
        let state = self.inner.store.get_torrent_state(job.id).ok().flatten();
        let mut files: BTreeSet<PathBuf> = state
            .into_iter()
            .flat_map(|s| s.info.files)
            .map(|f| PathBuf::from(f.path))
            .collect();
        let finished = receipt.and_then(|r| r.torrent.as_ref());
        files.extend(
            finished
                .into_iter()
                .flat_map(|t| &t.files)
                .map(|f| PathBuf::from(&f.path)),
        );
        let (own_root, scratch) = match &job.request.dest {
            Destination::Dir { path } => (root != *path, None),
            Destination::File { .. } => (false, None),
            Destination::CacheOnly => {
                let name = format!("torrent-{}", job.id);
                let around = root
                    .parent()
                    .filter(|p| p.file_name().is_some_and(|n| *n == *name));
                (true, around.map(Path::to_path_buf))
            }
        };
        Some(TorrentFiles {
            root,
            own_root,
            files: files.into_iter().collect(),
            scratch,
        })
    }
}
