//! Watch folders: files dropped into a folder become downloads.
//!
//! - `.torrent` files become torrent jobs;
//! - `.ndmlink`, `.url` and `.txt` files are read line by line; every
//!   `http(s)://` or `magnet:` line becomes a job (anything else is ignored;
//!   `.url` files in the Windows shortcut format work too);
//! - a processed file is **moved**, never deleted, into the folder's `done`
//!   subfolder (or the configured one), and its SHA-256 goes into a ledger, so
//!   the same content dropped again does not start the download again;
//! - half-written files are left alone: `notify` events are debounced and a
//!   file must keep the same size and modification time for a settle period
//!   before it is read.
//!
//! `notify` does not report files that are already there, so a folder is
//! scanned when it is added, on every debounced event and now and then
//! (network shares and some filesystems drop events). The ledger and the move
//! make scanning repeatedly harmless.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use ndm_types::Source;
use notify_debouncer_full::notify::RecursiveMode;
use notify_debouncer_full::{DebounceEventResult, new_debouncer};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// The largest link file read.
const MAX_LINK_BYTES: u64 = 1 << 20;
/// The largest `.torrent` read.
const MAX_TORRENT_BYTES: u64 = 16 << 20;

/// A folder to watch, with everything resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchSpec {
    /// Id (the database row).
    pub id: i64,
    /// The folder.
    pub path: PathBuf,
    /// Where the downloads go; `None` lets the host choose its default.
    pub dest: Option<PathBuf>,
    /// Where processed files are moved.
    pub done_dir: PathBuf,
}

impl WatchSpec {
    /// Resolve the configured `done_dir`: unset = `done`, relative = inside the folder.
    pub fn new(id: i64, path: PathBuf, dest: Option<PathBuf>, done_dir: Option<&str>) -> Self {
        let done = match done_dir.map(str::trim).filter(|d| !d.is_empty()) {
            None => path.join("done"),
            Some(d) => path.join(d), // an absolute `d` replaces the folder
        };
        Self {
            id,
            path,
            dest,
            done_dir: done,
        }
    }
}

/// What the watcher needs from the daemon.
#[async_trait]
pub trait WatchHost: Send + Sync {
    /// Has a file with this SHA-256 been processed before?
    async fn seen(&self, sha256: &str) -> bool;
    /// Start a download. An identical running or finished one may already
    /// exist (that is fine); an `Err` keeps the file where it is for a retry.
    async fn submit(&self, source: Source, dest: Option<&Path>) -> Result<(), String>;
    /// Remember that `file` (with this hash) was processed, and what came of it.
    async fn record(&self, sha256: &str, file: &Path, outcome: &str);
}

/// Timings and limits; tests shorten them.
#[derive(Debug, Clone)]
pub struct WatchOptions {
    /// Quiet time before filesystem events are acted on.
    pub debounce: Duration,
    /// A file must keep its size and modification time for this long.
    pub settle: Duration,
    /// Scan again after this long even without events.
    pub rescan: Duration,
}

impl Default for WatchOptions {
    fn default() -> Self {
        Self {
            debounce: Duration::from_secs(1),
            settle: Duration::from_secs(2),
            rescan: Duration::from_secs(60),
        }
    }
}

/// What one scan of a folder did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ScanReport {
    /// Jobs submitted.
    pub submitted: usize,
    /// Files moved because their content was processed before.
    pub duplicates: usize,
    /// Files still being written (look again soon).
    pub pending: usize,
    /// Files left alone because they hold nothing usable or could not be handled.
    pub skipped: usize,
}

/// The links in a text file: `http(s)` and `magnet` lines, once each, in order.
/// Blank lines, `#` and `;` comments, `[InternetShortcut]`-style sections and
/// anything else are ignored; `URL=` lines (Windows `.url` files) are unwrapped.
pub fn parse_links(text: &str) -> Vec<Source> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let mut line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.len() > 4 && line[..4].eq_ignore_ascii_case("url=") {
            line = line[4..].trim();
        }
        let lower = line.to_ascii_lowercase();
        let source = if lower.starts_with("http://") || lower.starts_with("https://") {
            Source::http(line).ok()
        } else if lower.starts_with("magnet:") {
            Source::magnet(line).ok()
        } else {
            None
        };
        if let Some(s) = source
            && seen.insert(s.display())
        {
            out.push(s);
        }
    }
    out
}

/// True for the file names a watcher looks at.
fn wanted(name: &str) -> Option<Kind> {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with('.') || lower.starts_with('~') || lower.ends_with('~') {
        return None;
    }
    match lower.rsplit_once('.')?.1 {
        "torrent" => Some(Kind::Torrent),
        "ndmlink" | "url" | "txt" => Some(Kind::Links),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Torrent,
    Links,
}

type Stamp = (u64, Option<SystemTime>);

fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    m.is_file().then(|| (m.len(), m.modified().ok()))
}

/// Scan one folder once. Files that are not ready are left for the next scan.
/// `ignored` remembers files that were looked at and found useless, so they
/// are neither re-read nor reported again until they change.
pub async fn scan_folder(
    host: &dyn WatchHost,
    spec: &WatchSpec,
    opts: &WatchOptions,
    ignored: &mut HashMap<PathBuf, Stamp>,
) -> ScanReport {
    let mut report = ScanReport::default();
    let Ok(mut dir) = tokio::fs::read_dir(&spec.path).await else {
        return report;
    };
    let mut files: Vec<(PathBuf, Kind)> = Vec::new();
    while let Ok(Some(entry)) = dir.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(kind) = wanted(&name) else { continue };
        if entry.file_type().await.is_ok_and(|t| t.is_file()) {
            files.push((entry.path(), kind));
        }
    }
    files.sort();
    for (path, kind) in files {
        let Some(first) = stamp(&path) else { continue };
        if ignored.get(&path) == Some(&first) {
            continue;
        }
        if first.0 == 0 {
            report.pending += 1;
            continue;
        }
        // Still being written? The size and time must hold still for the settle period.
        tokio::time::sleep(opts.settle).await;
        if stamp(&path) != Some(first) {
            report.pending += 1;
            continue;
        }
        match handle_file(host, spec, &path, kind, &mut report).await {
            Handled::Moved => {}
            Handled::Useless(why) => {
                tracing::warn!(file = %path.display(), "watch folder: {why}; leaving it alone");
                ignored.insert(path, first);
                report.skipped += 1;
            }
            Handled::Retry(why) => {
                tracing::warn!(file = %path.display(), "watch folder: {why}; will retry");
                report.skipped += 1;
            }
        }
    }
    report
}

enum Handled {
    Moved,
    Useless(String),
    Retry(String),
}

async fn handle_file(
    host: &dyn WatchHost,
    spec: &WatchSpec,
    path: &Path,
    kind: Kind,
    report: &mut ScanReport,
) -> Handled {
    let limit = match kind {
        Kind::Torrent => MAX_TORRENT_BYTES,
        Kind::Links => MAX_LINK_BYTES,
    };
    let bytes = match read_capped(path, limit).await {
        Ok(Some(b)) => b,
        Ok(None) => return Handled::Useless(format!("larger than {} MiB", limit >> 20)),
        Err(e) => return Handled::Retry(format!("cannot read it: {e}")),
    };
    let hash = hex::encode(Sha256::digest(&bytes));
    if host.seen(&hash).await {
        report.duplicates += 1;
        return finish(path, &spec.done_dir).await;
    }
    let sources = match kind {
        Kind::Torrent => match Source::torrent_file(&bytes) {
            Ok(s) => vec![s],
            Err(e) => return Handled::Useless(format!("not a usable torrent ({e})")),
        },
        Kind::Links => parse_links(&String::from_utf8_lossy(&bytes)),
    };
    if sources.is_empty() {
        return Handled::Useless("no http(s) or magnet links in it".into());
    }
    for s in &sources {
        if let Err(e) = host.submit(s.clone(), spec.dest.as_deref()).await {
            return Handled::Retry(format!("could not start {}: {e}", s.display()));
        }
    }
    report.submitted += sources.len();
    let outcome = match sources.len() {
        1 => "1 download".to_owned(),
        n => format!("{n} downloads"),
    };
    host.record(&hash, path, &outcome).await;
    finish(path, &spec.done_dir).await
}

async fn finish(path: &Path, done_dir: &Path) -> Handled {
    match move_to_done(path, done_dir).await {
        Ok(_) => Handled::Moved,
        Err(e) => Handled::Retry(format!("could not move it to {}: {e}", done_dir.display())),
    }
}

/// The file's bytes, or `None` if it is larger than `limit`.
async fn read_capped(path: &Path, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    use tokio::io::AsyncReadExt;
    let f = tokio::fs::File::open(path).await?;
    if f.metadata().await?.len() > limit {
        return Ok(None);
    }
    let mut buf = Vec::new();
    f.take(limit + 1).read_to_end(&mut buf).await?;
    Ok((buf.len() as u64 <= limit).then_some(buf))
}

/// Move `path` into `done_dir` (created if needed). A name that is taken gets
/// ` (1)`, ` (2)`... before its extension; nothing is ever overwritten.
pub async fn move_to_done(path: &Path, done_dir: &Path) -> std::io::Result<PathBuf> {
    tokio::fs::create_dir_all(done_dir).await?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_owned(), format!(".{e}")),
        _ => (name.clone(), String::new()),
    };
    let mut target = done_dir.join(&name);
    let mut n = 0;
    while tokio::fs::try_exists(&target).await? {
        n += 1;
        target = done_dir.join(format!("{stem} ({n}){ext}"));
    }
    if tokio::fs::rename(path, &target).await.is_err() {
        // Another filesystem: copy, then remove the original.
        tokio::fs::copy(path, &target).await?;
        tokio::fs::remove_file(path).await?;
    }
    Ok(target)
}

struct Running {
    spec: WatchSpec,
    task: JoinHandle<()>,
}

/// All watched folders of the daemon: starts, replaces and stops one task per folder.
pub struct Watchers {
    host: Arc<dyn WatchHost>,
    opts: WatchOptions,
    running: Mutex<HashMap<i64, Running>>,
}

impl Watchers {
    /// A manager with no folders yet.
    pub fn new(host: Arc<dyn WatchHost>, opts: WatchOptions) -> Self {
        Self {
            host,
            opts,
            running: Mutex::new(HashMap::new()),
        }
    }

    /// Make exactly `specs` the watched folders: new ones start (with a scan),
    /// removed ones stop, changed ones restart. Must run inside a tokio runtime.
    pub fn set_folders(&self, specs: Vec<WatchSpec>) {
        let mut running = self
            .running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let keep: HashSet<i64> = specs.iter().map(|s| s.id).collect();
        running.retain(|id, r| {
            let stay = keep.contains(id);
            if !stay {
                r.task.abort();
            }
            stay
        });
        for spec in specs {
            if running.get(&spec.id).is_some_and(|r| r.spec == spec) {
                continue;
            }
            if let Some(old) = running.remove(&spec.id) {
                old.task.abort();
            }
            let task = tokio::spawn(watch_task(
                Arc::clone(&self.host),
                spec.clone(),
                self.opts.clone(),
            ));
            running.insert(spec.id, Running { spec, task });
        }
    }

    /// Stop every folder.
    pub fn stop(&self) {
        self.set_folders(Vec::new());
    }
}

impl Drop for Watchers {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn watch_task(host: Arc<dyn WatchHost>, spec: WatchSpec, opts: WatchOptions) {
    let wake = Arc::new(Notify::new());
    // Keep the debouncer alive for as long as the task runs.
    let _debouncer = {
        let wake = Arc::clone(&wake);
        new_debouncer(opts.debounce, None, move |r: DebounceEventResult| {
            if r.is_ok() {
                wake.notify_one();
            }
        })
        .and_then(|mut d| {
            d.watch(&spec.path, RecursiveMode::NonRecursive)?;
            Ok(d)
        })
        .map_err(|e| {
            tracing::warn!(folder = %spec.path.display(), error = %e,
                "cannot watch the folder for changes; checking it every {:?} instead", opts.rescan);
        })
        .ok()
    };
    let mut ignored = HashMap::new();
    loop {
        let report = scan_folder(host.as_ref(), &spec, &opts, &mut ignored).await;
        // Files still being written: look again soon instead of waiting for the next event.
        let wait = if report.pending > 0 {
            opts.settle.max(Duration::from_millis(50)) * 2
        } else {
            opts.rescan
        };
        tokio::select! {
            () = wake.notified() => {}
            () = tokio::time::sleep(wait) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    struct FakeHost {
        seen: StdMutex<HashSet<String>>,
        submitted: StdMutex<Vec<(String, Option<PathBuf>)>>,
        fail: StdMutex<bool>,
    }

    #[async_trait]
    impl WatchHost for FakeHost {
        async fn seen(&self, h: &str) -> bool {
            self.seen.lock().unwrap().contains(h)
        }
        async fn submit(&self, s: Source, d: Option<&Path>) -> Result<(), String> {
            if *self.fail.lock().unwrap() {
                return Err("offline".into());
            }
            self.submitted
                .lock()
                .unwrap()
                .push((s.display(), d.map(Path::to_path_buf)));
            Ok(())
        }
        async fn record(&self, h: &str, _f: &Path, _o: &str) {
            self.seen.lock().unwrap().insert(h.to_owned());
        }
    }

    fn quick() -> WatchOptions {
        WatchOptions {
            debounce: Duration::from_millis(100),
            settle: Duration::from_millis(60),
            rescan: Duration::from_millis(300),
        }
    }

    fn spec(dir: &Path) -> WatchSpec {
        WatchSpec::new(1, dir.to_path_buf(), None, None)
    }

    const MAGNET: &str = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&dn=x";

    #[test]
    fn links_are_parsed_leniently() {
        let text = "\u{feff}# my list\n\nhttps://example.com/a.iso\n  HTTP://example.com/b.zip  \nftp://nope/x\nnot a link\n\
                    https://example.com/a.iso\nmagnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a\n\
                    [InternetShortcut]\nURL=https://example.com/c.bin\nmagnet:?broken\n";
        let got: Vec<String> = parse_links(text).iter().map(Source::display).collect();
        assert_eq!(
            got,
            [
                "https://example.com/a.iso",
                "http://example.com/b.zip",
                "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a",
                "https://example.com/c.bin",
            ]
        );
    }

    #[test]
    fn file_names_are_filtered() {
        assert_eq!(wanted("a.torrent"), Some(Kind::Torrent));
        assert_eq!(wanted("A.TXT"), Some(Kind::Links));
        assert_eq!(wanted("x.ndmlink"), Some(Kind::Links));
        assert_eq!(wanted("x.url"), Some(Kind::Links));
        assert_eq!(wanted(".hidden.txt"), None);
        assert_eq!(wanted("a.torrent.part"), None);
        assert_eq!(wanted("notes.md"), None);
        assert_eq!(wanted("noext"), None);
    }

    #[test]
    fn done_dir_resolution() {
        let p = PathBuf::from("/w");
        assert_eq!(
            WatchSpec::new(1, p.clone(), None, None).done_dir,
            Path::new("/w/done")
        );
        assert_eq!(
            WatchSpec::new(1, p.clone(), None, Some("seen")).done_dir,
            Path::new("/w/seen")
        );
        assert_eq!(
            WatchSpec::new(1, p, None, Some("/elsewhere/done")).done_dir,
            Path::new("/elsewhere/done")
        );
    }

    #[tokio::test]
    async fn links_become_jobs_and_the_file_moves_to_done() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("list.txt"),
            format!("https://example.com/a.bin\nrubbish\n{MAGNET}\n"),
        )
        .unwrap();
        std::fs::write(dir.path().join("readme.md"), "https://example.com/z").unwrap();
        let host = FakeHost::default();
        let mut spec = spec(dir.path());
        spec.dest = Some(PathBuf::from("/data/dl"));
        let r = scan_folder(&host, &spec, &quick(), &mut HashMap::new()).await;
        assert_eq!(r.submitted, 2);
        let sub = host.submitted.lock().unwrap().clone();
        assert_eq!(sub.len(), 2);
        assert_eq!(sub[0].1.as_deref(), Some(Path::new("/data/dl")));
        assert!(!dir.path().join("list.txt").exists());
        assert!(dir.path().join("done/list.txt").exists());
        // Other file types stay.
        assert!(dir.path().join("readme.md").exists());
    }

    #[tokio::test]
    async fn the_same_content_is_not_started_twice_but_is_still_moved() {
        let dir = tempfile::tempdir().unwrap();
        let host = FakeHost::default();
        let spec = spec(dir.path());
        std::fs::write(dir.path().join("a.txt"), "https://example.com/a.bin\n").unwrap();
        scan_folder(&host, &spec, &quick(), &mut HashMap::new()).await;
        // Same content, different name.
        std::fs::write(dir.path().join("b.txt"), "https://example.com/a.bin\n").unwrap();
        // Same name again: the done folder already has `a.txt`.
        std::fs::write(dir.path().join("a.txt"), "https://example.com/a.bin\n").unwrap();
        let r = scan_folder(&host, &spec, &quick(), &mut HashMap::new()).await;
        assert_eq!((r.submitted, r.duplicates), (0, 2));
        assert_eq!(host.submitted.lock().unwrap().len(), 1);
        let mut names: Vec<String> = std::fs::read_dir(dir.path().join("done"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["a (1).txt", "a.txt", "b.txt"]);
    }

    #[tokio::test]
    async fn useless_files_stay_and_are_not_reread() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), "buy milk\n").unwrap();
        std::fs::write(dir.path().join("bad.torrent"), "not bencode").unwrap();
        let host = FakeHost::default();
        let spec = spec(dir.path());
        let mut ignored = HashMap::new();
        let r = scan_folder(&host, &spec, &quick(), &mut ignored).await;
        assert_eq!((r.submitted, r.skipped), (0, 2));
        assert!(dir.path().join("notes.txt").exists());
        assert!(dir.path().join("bad.torrent").exists());
        let r = scan_folder(&host, &spec, &quick(), &mut ignored).await;
        assert_eq!(r.skipped, 0, "remembered, not reported again");
        // Edited into something useful: picked up.
        std::fs::write(dir.path().join("notes.txt"), "https://example.com/x\n").unwrap();
        let r = scan_folder(&host, &spec, &quick(), &mut ignored).await;
        assert_eq!(r.submitted, 1);
    }

    #[tokio::test]
    async fn torrent_files_become_torrent_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let t =
            b"d4:infod6:lengthi5e4:name1:a12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAAee";
        std::fs::write(dir.path().join("x.torrent"), t).unwrap();
        let host = FakeHost::default();
        let r = scan_folder(&host, &spec(dir.path()), &quick(), &mut HashMap::new()).await;
        assert_eq!(r.submitted, 1);
        assert!(host.submitted.lock().unwrap()[0].0.starts_with("torrent:"));
        assert!(dir.path().join("done/x.torrent").exists());
    }

    #[tokio::test]
    async fn a_failed_submit_keeps_the_file_for_a_retry() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.url"),
            "[InternetShortcut]\nURL=https://example.com/a\n",
        )
        .unwrap();
        let host = FakeHost::default();
        *host.fail.lock().unwrap() = true;
        let spec = spec(dir.path());
        let r = scan_folder(&host, &spec, &quick(), &mut HashMap::new()).await;
        assert_eq!(r.submitted, 0);
        assert!(dir.path().join("a.url").exists());
        *host.fail.lock().unwrap() = false;
        let r = scan_folder(&host, &spec, &quick(), &mut HashMap::new()).await;
        assert_eq!(r.submitted, 1);
        assert!(dir.path().join("done/a.url").exists());
    }

    #[tokio::test]
    async fn a_file_that_is_still_growing_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.txt");
        std::fs::write(&path, "https://example.com/a").unwrap();
        let host = FakeHost::default();
        let spec = spec(dir.path());
        let opts = WatchOptions {
            settle: Duration::from_millis(200),
            ..quick()
        };
        let writer = {
            let path = path.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(80)).await;
                std::fs::write(&path, "https://example.com/abcdefg\n").unwrap();
            })
        };
        let r = scan_folder(&host, &spec, &opts, &mut HashMap::new()).await;
        writer.await.unwrap();
        assert_eq!((r.submitted, r.pending), (0, 1));
        assert!(path.exists());
        let r = scan_folder(&host, &spec, &opts, &mut HashMap::new()).await;
        assert_eq!(r.submitted, 1);
    }

    #[tokio::test]
    async fn an_empty_file_waits() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "").unwrap();
        let host = FakeHost::default();
        let r = scan_folder(&host, &spec(dir.path()), &quick(), &mut HashMap::new()).await;
        assert_eq!((r.pending, r.submitted), (1, 0));
    }

    #[tokio::test]
    async fn the_watcher_picks_up_files_dropped_later_and_ones_already_there() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("early.txt"), "https://example.com/early\n").unwrap();
        let host = Arc::new(FakeHost::default());
        let w = Watchers::new(host.clone(), quick());
        w.set_folders(vec![spec(dir.path())]);
        wait_for(|| host.submitted.lock().unwrap().len() == 1).await;
        std::fs::write(dir.path().join("late.txt"), "https://example.com/late\n").unwrap();
        wait_for(|| host.submitted.lock().unwrap().len() == 2).await;
        assert!(dir.path().join("done/late.txt").exists());
        // Removing the folder stops the task: later files stay.
        w.set_folders(Vec::new());
        tokio::time::sleep(Duration::from_millis(100)).await;
        std::fs::write(dir.path().join("after.txt"), "https://example.com/after\n").unwrap();
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert!(dir.path().join("after.txt").exists());
        assert_eq!(host.submitted.lock().unwrap().len(), 2);
    }

    async fn wait_for(cond: impl Fn() -> bool) {
        for _ in 0..100 {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("condition not reached in 10 s");
    }
}
