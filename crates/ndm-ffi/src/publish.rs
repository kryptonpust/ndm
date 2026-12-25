//! Finished files leave the app's own storage: into the phone's Downloads (MediaStore) or
//! into a folder the person chose. The app copies through [`Host`]; what was copied where is
//! stored with the job, so a process killed half-way neither loses a file nor leaves two.
//!
//! For one file: `begin` (an entry that is not visible yet) -> its address is stored ->
//! `copy` -> the finished entry is stored -> the private file is removed. After a kill, a
//! stored address that is not finished is discarded and the file is copied again; the
//! private file is only ever removed once its public copy is stored.

use std::path::{Component, Path, PathBuf};

use ndm_store::Store;
use ndm_types::{JobId, Receipt};
use serde::{Deserialize, Serialize};

use crate::records::OpenTarget;

/// A failure on the Kotlin side, in words.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum HostError {
    #[error("{reason}")]
    Failed { reason: String },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for HostError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        HostError::Failed { reason: e.reason }
    }
}

/// The network and the battery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, uniffi::Record)]
pub struct Conditions {
    pub metered: Option<bool>,
    pub on_battery: Option<bool>,
    /// Charge of the battery, 0 to 100.
    pub battery_percent: Option<u8>,
}

/// What only the phone can answer or do. Called from background threads.
#[uniffi::export(with_foreign)]
pub trait Host: Send + Sync {
    fn conditions(&self) -> Conditions;
    /// Create an invisible entry for `relative_path` ("Show/Disc 1/a.mkv") in the folder
    /// `tree_uri` (`None`: Downloads); returns its address.
    fn publish_begin(
        &self,
        tree_uri: Option<String>,
        relative_path: String,
        size: u64,
    ) -> Result<String, HostError>;
    /// Copy the file into the entry and make it visible; returns its name there.
    fn publish_copy(&self, path: String, uri: String, size: u64) -> Result<String, HostError>;
    /// The name of an entry that is complete and visible; `None` for anything else.
    fn publish_finished(&self, uri: String, size: u64) -> Option<String>;
    /// Remove published files or an unfinished entry. True when none is left.
    fn remove(&self, uris: Vec<String>) -> bool;
    /// Move published files to the system's trash, or bring them back.
    fn set_trashed(&self, uris: Vec<String>, trashed: bool) -> bool;
    /// Where a published file is on disk, if this app may read it there by its path.
    fn published_path(&self, uri: String) -> Option<String>;
    /// Encrypt this phone's device keys with a key of the Android Keystore.
    fn seal_keys(&self, plain: Vec<u8>) -> Result<Vec<u8>, HostError>;
    /// The reverse. Fails when the Keystore key is gone; never makes a new one.
    fn open_keys(&self, sealed: Vec<u8>) -> Result<Vec<u8>, HostError>;
    /// A line for the system log.
    fn log(&self, line: String);
}

/// The folder downloads are published in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Target {
    /// A tree the person chose; `None`: the phone's Downloads.
    pub tree_uri: Option<String>,
    pub label: String,
}

/// One published file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Published {
    /// Position in the torrent.
    pub index: Option<u32>,
    pub uri: String,
    /// As it is called there, with its folders.
    pub path: String,
    pub size: u64,
}

/// What the app remembers about a job beside the store's own record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Extra {
    pub target: Target,
    pub files: Vec<Published>,
    /// The file being copied: where from, and the entry it goes to.
    pub started: Option<(String, String)>,
    /// All files of the job are published.
    pub done: bool,
    /// Why publishing failed.
    pub error: Option<String>,
    /// In the system's trash; the job goes once "Undo" has run out.
    pub trashed: bool,
}

fn key(id: JobId) -> String {
    format!("android.job.{id}")
}

impl Extra {
    pub(crate) fn load(store: &Store, id: JobId) -> Option<Self> {
        let text = store.get_setting(&key(id)).ok().flatten()?;
        serde_json::from_str(&text).ok()
    }

    pub(crate) fn save(&self, store: &Store, id: JobId) {
        let r = serde_json::to_string(self)
            .map_err(|e| e.to_string())
            .and_then(|t| store.set_setting(&key(id), &t).map_err(|e| e.to_string()));
        if let Err(e) = r {
            tracing::error!(job = %id, "could not store where the files are: {e}");
        }
    }

    pub(crate) fn forget(store: &Store, id: JobId) {
        if let Err(e) = store.delete_setting(&key(id)) {
            tracing::warn!(job = %id, "could not forget the job: {e}");
        }
    }

    pub(crate) fn uris(&self) -> Vec<String> {
        self.files.iter().map(|f| f.uri.clone()).collect()
    }

    pub(crate) fn targets(&self) -> Vec<OpenTarget> {
        self.files.iter().map(open_target).collect()
    }

    /// "Downloads/ubuntu.iso", or the folder of several files.
    pub(crate) fn shown_path(&self) -> String {
        let label = &self.target.label;
        match self.files.as_slice() {
            [] => label.clone(),
            [one] => format!("{label}/{}", one.path),
            [one, ..] => match one.path.split_once('/') {
                Some((folder, _)) => format!("{label}/{folder}"),
                None => label.clone(),
            },
        }
    }
}

pub(crate) fn open_target(f: &Published) -> OpenTarget {
    let name = f.path.rsplit('/').next().unwrap_or(&f.path).to_owned();
    OpenTarget {
        uri: f.uri.clone(),
        mime: ndm_types::media::media_type(&name).map(str::to_owned),
        name,
    }
}

/// A finished file in the app's storage.
struct Local {
    index: Option<u32>,
    path: PathBuf,
    relative: String,
    size: u64,
}

fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    parts.join("/")
}

fn local_files(root: &Path, r: &Receipt) -> Vec<Local> {
    match &r.torrent {
        None => vec![Local {
            index: None,
            relative: relative(root, &r.path),
            path: r.path.clone(),
            size: r.size,
        }],
        Some(t) => t
            .files
            .iter()
            .map(|f| Local {
                index: Some(f.index),
                relative: relative(root, Path::new(&f.disk_path)),
                path: PathBuf::from(&f.disk_path),
                size: f.size,
            })
            .collect(),
    }
}

/// Publish every file of a finished job that is not published yet. Blocking; safe to call
/// again after a failure or a kill at any point.
pub(crate) fn publish(
    host: &dyn Host,
    store: &Store,
    root: &Path,
    id: JobId,
    receipt: &Receipt,
    lost: &str,
) -> Extra {
    let mut x = Extra::load(store, id).unwrap_or_default();
    let result = publish_files(host, store, root, id, receipt, lost, &mut x);
    match result {
        Ok(()) => {
            x.done = true;
            x.error = None;
        }
        Err(e) => {
            tracing::warn!(job = %id, "publishing failed: {e}");
            x.error = Some(e);
        }
    }
    x.save(store, id);
    if x.done {
        remove_local(root, receipt);
    }
    x
}

fn publish_files(
    host: &dyn Host,
    store: &Store,
    root: &Path,
    id: JobId,
    receipt: &Receipt,
    lost: &str,
    x: &mut Extra,
) -> Result<(), String> {
    for f in local_files(root, receipt) {
        if x.files
            .iter()
            .any(|p| p.index == f.index && p.size == f.size)
        {
            continue;
        }
        let from = f.path.to_string_lossy().into_owned();
        let folder = f.relative.rsplit_once('/').map(|(d, _)| d.to_owned());
        let mut done = None;
        if let Some((path, uri)) = x.started.take() {
            // A copy was cut short, or finished without the app hearing of it.
            done = (path == from)
                .then(|| host.publish_finished(uri.clone(), f.size))
                .flatten()
                .map(|name| (uri.clone(), name));
            if done.is_none() {
                host.remove(vec![uri]);
            }
            x.save(store, id);
        }
        let (uri, name) = match done {
            Some(d) => d,
            None => {
                let there =
                    std::fs::metadata(&f.path).is_ok_and(|m| m.is_file() && m.len() == f.size);
                if !there {
                    return Err(lost.to_owned());
                }
                let uri = host
                    .publish_begin(x.target.tree_uri.clone(), f.relative.clone(), f.size)
                    .map_err(|e| e.to_string())?;
                x.started = Some((from.clone(), uri.clone()));
                x.save(store, id);
                match host.publish_copy(from, uri.clone(), f.size) {
                    Ok(name) => (uri, name),
                    Err(e) => {
                        host.remove(vec![uri]);
                        x.started = None;
                        return Err(e.to_string());
                    }
                }
            }
        };
        x.files.retain(|p| p.index != f.index);
        x.files.push(Published {
            index: f.index,
            uri,
            path: folder.map_or_else(|| name.clone(), |d| format!("{d}/{name}")),
            size: f.size,
        });
        x.started = None;
        x.save(store, id);
    }
    Ok(())
}

/// Remove the app's own copy: the file, or the whole folder of a torrent, and the folders
/// above it that are empty then (another device may have asked for a subfolder).
pub(crate) fn remove_local(root: &Path, r: &Receipt) {
    if r.path == root || !r.path.starts_with(root) {
        return;
    }
    let gone = if r.path.is_dir() {
        std::fs::remove_dir_all(&r.path)
    } else {
        std::fs::remove_file(&r.path)
    };
    if let Err(e) = gone
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("could not remove {}: {e}", r.path.display());
    }
    for dir in r.path.ancestors().skip(1).take_while(|d| *d != root) {
        // Fails, as it should, while something is in it.
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use ndm_types::{JobRequest, Source};

    use super::*;

    /// "MediaStore" as a folder: an entry is `<n>.pending` until it is complete.
    pub(crate) struct FakeHost {
        pub dir: PathBuf,
        pub fail: Mutex<Option<String>>,
        pub state: Mutex<Conditions>,
        pub no_key: Mutex<bool>,
        n: Mutex<u32>,
    }

    impl FakeHost {
        pub(crate) fn new(dir: PathBuf) -> Self {
            std::fs::create_dir_all(&dir).unwrap();
            Self {
                dir,
                fail: Mutex::new(None),
                state: Mutex::new(Conditions::default()),
                no_key: Mutex::new(false),
                n: Mutex::new(0),
            }
        }

        pub(crate) fn visible(&self) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(&self.dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        }
    }

    impl Host for FakeHost {
        fn conditions(&self) -> Conditions {
            *self.state.lock().unwrap()
        }
        fn publish_begin(
            &self,
            _tree: Option<String>,
            relative_path: String,
            _size: u64,
        ) -> Result<String, HostError> {
            let mut n = self.n.lock().unwrap();
            *n += 1;
            let p = self
                .dir
                .join(format!("{n}-{}", relative_path.replace('/', "_")));
            std::fs::write(p.with_extension("pending"), b"").unwrap();
            Ok(p.display().to_string())
        }
        fn publish_copy(&self, path: String, uri: String, _size: u64) -> Result<String, HostError> {
            if let Some(reason) = self.fail.lock().unwrap().clone() {
                return Err(HostError::Failed { reason });
            }
            let to = PathBuf::from(&uri);
            std::fs::copy(path, &to).unwrap();
            std::fs::remove_file(to.with_extension("pending")).unwrap();
            Ok(to.file_name().unwrap().to_string_lossy().into_owned())
        }
        fn publish_finished(&self, uri: String, size: u64) -> Option<String> {
            let m = std::fs::metadata(&uri).ok()?;
            (m.len() == size).then(|| {
                Path::new(&uri)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
        }
        fn remove(&self, uris: Vec<String>) -> bool {
            for u in uris {
                let _ = std::fs::remove_file(&u);
                let _ = std::fs::remove_file(Path::new(&u).with_extension("pending"));
            }
            true
        }
        fn set_trashed(&self, _uris: Vec<String>, _trashed: bool) -> bool {
            true
        }
        fn published_path(&self, uri: String) -> Option<String> {
            Some(uri)
        }
        fn seal_keys(&self, plain: Vec<u8>) -> Result<Vec<u8>, HostError> {
            Ok(plain.iter().map(|b| b ^ 0x55).collect())
        }
        fn open_keys(&self, sealed: Vec<u8>) -> Result<Vec<u8>, HostError> {
            if *self.no_key.lock().unwrap() {
                return Err(HostError::Failed {
                    reason: "the Keystore key is gone".into(),
                });
            }
            self.seal_keys(sealed)
        }
        fn log(&self, line: String) {
            eprintln!("{line}");
        }
    }

    fn receipt(id: JobId, path: PathBuf, size: u64) -> Receipt {
        Receipt {
            job_id: id,
            source_url: String::new(),
            final_url: String::new(),
            path,
            size,
            sha256: String::new(),
            blake3: String::new(),
            verified: None,
            etag: None,
            last_modified: None,
            started_at_ms: 0,
            finished_at_ms: 0,
            bytes_downloaded: size,
            restarts: 0,
            from_cache: false,
            torrent: None,
            publisher: None,
        }
    }

    fn setup() -> (tempfile::TempDir, FakeHost, Store, PathBuf, JobId, Receipt) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("app");
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(&tmp.path().join("db")).unwrap();
        let req = JobRequest::to_dir(Source::http("https://e.org/a.bin").unwrap(), &root);
        let id = store.insert_job(&req).unwrap().id;
        let file = root.join("a.bin");
        std::fs::write(&file, b"hello").unwrap();
        let host = FakeHost::new(tmp.path().join("public"));
        (tmp, host, store, root, id, receipt(id, file, 5))
    }

    #[test]
    fn a_file_is_moved_out_once() {
        let (_t, host, store, root, id, r) = setup();
        let x = publish(&host, &store, &root, id, &r, "lost");
        assert!(x.done && x.error.is_none());
        assert_eq!(host.visible(), ["1-a.bin"]);
        assert!(!root.join("a.bin").exists());
        // Again: nothing more happens.
        assert!(publish(&host, &store, &root, id, &r, "lost").done);
        assert_eq!(host.visible(), ["1-a.bin"]);
    }

    #[test]
    fn a_copy_cut_short_starts_over_and_leaves_no_second_file() {
        let (_t, host, store, root, id, r) = setup();
        let from = root.join("a.bin").display().to_string();
        let uri = host.publish_begin(None, "a.bin".into(), 5).unwrap();
        std::fs::write(&uri, b"he").unwrap();
        Extra {
            started: Some((from, uri)),
            ..Extra::default()
        }
        .save(&store, id);
        let x = publish(&host, &store, &root, id, &r, "lost");
        assert!(x.done);
        assert_eq!(host.visible(), ["2-a.bin"]);
        assert_eq!(std::fs::read(&x.files[0].uri).unwrap(), b"hello");
    }

    #[test]
    fn a_finished_copy_nobody_heard_of_is_taken() {
        let (_t, host, store, root, id, r) = setup();
        let from = root.join("a.bin").display().to_string();
        let uri = host.publish_begin(None, "a.bin".into(), 5).unwrap();
        host.publish_copy(from.clone(), uri.clone(), 5).unwrap();
        Extra {
            started: Some((from, uri)),
            ..Extra::default()
        }
        .save(&store, id);
        assert!(publish(&host, &store, &root, id, &r, "lost").done);
        assert_eq!(host.visible(), ["1-a.bin"]);
        assert!(!root.join("a.bin").exists());
    }

    #[test]
    fn a_failure_keeps_the_file_and_can_be_repeated() {
        let (_t, host, store, root, id, r) = setup();
        *host.fail.lock().unwrap() = Some("no space".into());
        let x = publish(&host, &store, &root, id, &r, "lost");
        assert_eq!(x.error.as_deref(), Some("no space"));
        assert!(!x.done && root.join("a.bin").exists());
        assert!(host.visible().is_empty());
        *host.fail.lock().unwrap() = None;
        assert!(publish(&host, &store, &root, id, &r, "lost").done);
    }

    #[test]
    fn a_missing_file_says_so() {
        let (_t, host, store, root, id, r) = setup();
        std::fs::remove_file(root.join("a.bin")).unwrap();
        let x = publish(&host, &store, &root, id, &r, "lost");
        assert_eq!(x.error.as_deref(), Some("lost"));
    }
}
