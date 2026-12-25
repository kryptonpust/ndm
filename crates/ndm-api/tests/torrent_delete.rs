//! Deleting a torrent job removes the torrent's files and nothing else in its folder.
#![allow(missing_docs)]
#![cfg(unix)]

use std::collections::HashMap;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ndm_api::{EventBus, FileOps, JobService};
use ndm_engine::{Engine, EngineConfig};
use ndm_proto::{DeleteMode, FileFate};
use ndm_store::Store;
use ndm_torrent::{LazySession, TorrentConfig};
use ndm_types::torrent::{ReceiptFile, TorrentFile, TorrentInfo, TorrentJobState, TorrentReceipt};
use ndm_types::{JobId, JobRequest, JobState, Receipt, Resolved, Source};

const HASH: &str = "c12fe1c06bba254a9dc9f519b335aa7c1367a88a";

/// A trash in memory: what was moved where.
struct Bin {
    dir: PathBuf,
    held: Mutex<HashMap<PathBuf, PathBuf>>,
    moved: Mutex<Vec<PathBuf>>,
}

impl FileOps for Bin {
    fn trash(&self, path: &Path) -> io::Result<()> {
        let mut moved = self.moved.lock().expect("lock");
        let to = self.dir.join(moved.len().to_string());
        std::fs::rename(path, &to)?;
        moved.push(path.to_path_buf());
        self.held
            .lock()
            .expect("lock")
            .insert(path.to_path_buf(), to);
        Ok(())
    }

    fn restore(&self, path: &Path) -> io::Result<()> {
        let from = self.held.lock().expect("lock").remove(path);
        std::fs::rename(from.ok_or(io::ErrorKind::NotFound)?, path)
    }

    fn can_restore(&self) -> bool {
        true
    }
}

struct Fx {
    dir: tempfile::TempDir,
    store: Store,
    engine: Engine,
}

impl Fx {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tmp");
        let store = Store::open(&dir.path().join("ndm.db")).expect("store");
        let engine = Engine::new(EngineConfig::default(), store.clone()).expect("engine");
        engine.set_torrent_provider(Arc::new(LazySession::new(TorrentConfig::local(
            dir.path().join("torrent"),
        ))));
        std::fs::create_dir_all(dir.path().join("out")).expect("out");
        Self { dir, store, engine }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    fn write(&self, p: &str, text: &str) -> PathBuf {
        let p = self.path(p);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
        std::fs::write(&p, text).expect("write");
        p
    }

    /// A job for a torrent of `files` whose place is `root`: paused, or finished.
    fn job(&self, dest: &str, root: &str, files: &[&str], finished: bool) -> JobId {
        let mut req = JobRequest::to_dir(
            Source::magnet(&format!("magnet:?xt=urn:btih:{HASH}")).expect("magnet"),
            self.path(dest),
        );
        // Two jobs for one torrent must not be taken for one request.
        req.client_key = Some(format!("{dest} {root}"));
        let id = self.engine.submit(&req, false).expect("submit").id;
        let root = self.path(root);
        let name = if files.len() == 1 { files[0] } else { "pack" };
        self.store
            .save_fresh_resolution(
                id,
                &Resolved {
                    final_url: req.source.display(),
                    size: None,
                    accepts_ranges: false,
                    content_type: None,
                    etag: None,
                    last_modified: None,
                    filename: name.into(),
                    part_path: root.clone(),
                    restarts: 0,
                    target: None,
                    together: None,
                },
            )
            .expect("resolved");
        let info = TorrentInfo {
            info_hash: HASH.into(),
            info_hash_v2: None,
            name: name.into(),
            piece_length: 16384,
            piece_count: 1,
            total_size: 0,
            private: false,
            files: files
                .iter()
                .zip(0..)
                .map(|(p, index)| TorrentFile {
                    index,
                    path: (*p).into(),
                    size: 4,
                    selected: true,
                    first: false,
                })
                .collect(),
        };
        let state = TorrentJobState {
            info,
            file_done: Vec::new(),
        };
        self.store
            .put_torrent_state(id, &state, None)
            .expect("state");
        if !finished {
            self.store.set_state(id, &JobState::Paused).expect("pause");
            return id;
        }
        self.store
            .set_state(id, &JobState::Materialising)
            .expect("state");
        let on_receipt: Vec<ReceiptFile> = state
            .info
            .files
            .iter()
            .map(|f| ReceiptFile {
                index: f.index,
                path: f.path.clone(),
                disk_path: root.join(&f.path).to_string_lossy().into_owned(),
                size: f.size,
                sha256: String::new(),
                blake3: String::new(),
            })
            .collect();
        let path = match on_receipt.as_slice() {
            [one] => PathBuf::from(&one.disk_path),
            _ => root,
        };
        self.store
            .finish_job(&Receipt {
                job_id: id,
                source_url: req.source.display(),
                final_url: req.source.display(),
                path,
                size: 4,
                sha256: String::new(),
                blake3: String::new(),
                verified: None,
                etag: None,
                last_modified: None,
                started_at_ms: 0,
                finished_at_ms: 0,
                bytes_downloaded: 4,
                restarts: 0,
                from_cache: false,
                torrent: Some(TorrentReceipt {
                    info_hash: HASH.into(),
                    info_hash_v2: None,
                    name: name.into(),
                    piece_length: 16384,
                    piece_count: 1,
                    files: on_receipt,
                    uploaded_bytes: 0,
                }),
                publisher: None,
            })
            .expect("finish");
        id
    }

    fn service(&self) -> (JobService, Arc<Bin>) {
        let svc = JobService::start(self.engine.clone(), EventBus::default()).expect("service");
        let bin = Arc::new(Bin {
            dir: self.path("bin"),
            held: Mutex::default(),
            moved: Mutex::default(),
        });
        std::fs::create_dir_all(&bin.dir).expect("bin");
        svc.set_file_ops(bin.clone());
        (svc, bin)
    }
}

const FILES: [&str; 3] = ["a", "sub/b", "linked/c"];

/// The torrent's three files, one of them behind a link out of its folder, beside files of
/// the person's own.
fn mixed(fx: &Fx) -> Vec<PathBuf> {
    fx.write("out/pack/a", "data");
    fx.write("out/pack/sub/b", "data");
    let outside = fx.write("elsewhere/c", "keep");
    symlink(fx.path("elsewhere"), fx.path("out/pack/linked")).expect("link");
    vec![
        outside,
        fx.write("out/pack/mine.txt", "keep"),
        fx.write("out/pack/sub/mine", "keep"),
    ]
}

fn all_there(files: &[PathBuf]) {
    for f in files {
        assert_eq!(std::fs::read_to_string(f).expect("kept"), "keep", "{f:?}");
    }
}

#[tokio::test]
async fn an_unfinished_torrent_takes_only_its_own_files_with_it() {
    for mode in [
        DeleteMode::ListOnly,
        DeleteMode::Permanent,
        DeleteMode::Trash,
    ] {
        let fx = Fx::new();
        let kept = mixed(&fx);
        let id = fx.job("out", "out/pack", &FILES, false);
        let (svc, _bin) = fx.service();
        svc.delete(id, mode).await.expect("delete");
        all_there(&kept);
        assert!(!fx.path("out/pack/a").exists(), "{mode:?}");
        assert!(!fx.path("out/pack/sub/b").exists(), "{mode:?}");
    }
}

#[tokio::test]
async fn a_folder_with_other_things_in_it_stays_and_undo_brings_the_files_back() {
    let fx = Fx::new();
    let kept = mixed(&fx);
    let id = fx.job("out", "out/pack", &FILES, true);
    let (svc, _bin) = fx.service();
    let out = svc.delete(id, DeleteMode::Trash).await.expect("delete");
    assert_eq!(out.file, FileFate::Trashed);
    assert!(out.undoable);
    all_there(&kept);
    assert!(!fx.path("out/pack/a").exists());
    svc.restore(id).expect("undo");
    assert!(fx.path("out/pack/a").exists());
    assert!(fx.path("out/pack/sub/b").exists());

    // And for good.
    let out = svc.delete(id, DeleteMode::Permanent).await.expect("delete");
    assert_eq!(out.file, FileFate::Deleted);
    all_there(&kept);
    assert!(!fx.path("out/pack/sub/b").exists());
}

#[tokio::test]
async fn a_folder_that_is_all_the_torrents_goes_to_the_trash_whole() {
    let fx = Fx::new();
    fx.write("out/pack/a", "data");
    fx.write("out/pack/sub/b", "data");
    let id = fx.job("out", "out/pack", &["a", "sub/b"], true);
    let (svc, bin) = fx.service();
    svc.delete(id, DeleteMode::Trash).await.expect("delete");
    assert_eq!(*bin.moved.lock().expect("lock"), [fx.path("out/pack")]);
    svc.restore(id).expect("undo");
    assert!(fx.path("out/pack/sub/b").exists());

    svc.delete(id, DeleteMode::Permanent).await.expect("delete");
    assert!(!fx.path("out/pack").exists());
    assert!(fx.path("out").is_dir());
}

#[tokio::test]
async fn files_of_another_finished_torrent_stay() {
    let fx = Fx::new();
    let shared = fx.write("out/pack/a", "keep");
    fx.write("out/pack/b", "data");
    fx.job("out", "out/pack", &["a"], true);
    let id = fx.job("./out", "out/pack", &["a", "b"], false);
    let (svc, _bin) = fx.service();
    svc.delete(id, DeleteMode::Permanent).await.expect("delete");
    all_there(&[shared]);
    assert!(!fx.path("out/pack/b").exists());
}

#[tokio::test]
async fn one_file_in_the_chosen_folder_leaves_the_folder() {
    let fx = Fx::new();
    fx.write("out/a", "data");
    let id = fx.job("out", "out", &["a"], false);
    let (svc, _bin) = fx.service();
    svc.delete(id, DeleteMode::ListOnly).await.expect("delete");
    assert!(!fx.path("out/a").exists());
    assert!(fx.path("out").is_dir());
}

#[tokio::test]
async fn a_deleted_torrent_leaves_nothing_to_resume_it_with() {
    let fx = Fx::new();
    let print = fx.write(&format!("torrent/resume/{HASH}.fp"), "names");
    let bits = fx.write(&format!("torrent/resume/{HASH}.bitv"), "x");
    let first = fx.job("out", "out/pack", &["a"], false);
    let second = fx.job("out2", "out2/pack", &["a"], false);
    let (svc, _bin) = fx.service();
    svc.delete(first, DeleteMode::ListOnly)
        .await
        .expect("delete");
    assert!(print.exists() && bits.exists(), "the other job uses them");
    svc.delete(second, DeleteMode::ListOnly)
        .await
        .expect("delete");
    assert!(!print.exists() && !bits.exists());
}
