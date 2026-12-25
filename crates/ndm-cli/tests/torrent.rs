//! BitTorrent end to end: the real `ndm` binary and a real daemon process
//! download from a seeder in this process, over loopback only (no DHT, no
//! trackers, no multicast; the daemon runs with `--torrent-net local`).
#![allow(missing_docs)]
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use ndm_client::{Client, ClientConfig, JobView, Paths};
use ndm_torrent::{
    AddRequest, Phase, TorrentConfig, TorrentDriver, TorrentSession, TorrentSource,
    create_torrent_file,
};
use ndm_types::torrent::TorrentInfo;
use ndm_types::{JobId, JobRequest, JobState, Source};
use sha2::{Digest, Sha256};

const A: usize = 500_000;
const B: usize = 300_000;
const C: usize = 200_000;
/// The seeder's upload cap: the 700 kB subset takes about six seconds.
const SEED_BPS: u32 = 120_000;

fn data(seed: u8, len: usize) -> Vec<u8> {
    let mut x = u32::from(seed).wrapping_mul(2_654_435_761).wrapping_add(1);
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 11) as u8
        })
        .collect()
}

fn sha256(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

fn content(path: &str) -> Vec<u8> {
    match path {
        "a.bin" => data(1, A),
        "sub/b.bin" => data(2, B),
        "c.txt" => data(3, C),
        other => panic!("unexpected file {other}"),
    }
}

struct Seed {
    session: TorrentSession,
    torrent: Vec<u8>,
    hash: String,
    addr: std::net::SocketAddr,
}

async fn seeder(root: &Path) -> Seed {
    let files = ["a.bin", "sub/b.bin", "c.txt"].map(|f| (f, content(f)));
    seeder_of(root, &files).await
}

async fn seeder_of(root: &Path, files: &[(&str, Vec<u8>)]) -> Seed {
    let seed_root = root.join("seed");
    let pack = seed_root.join("pack");
    for (name, data) in files {
        let path = pack.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, data).expect("write");
    }
    let (torrent, hash) = create_torrent_file(&pack, Some(16384))
        .await
        .expect("create");
    let mut cfg = TorrentConfig::local(root.join("seeder-state"));
    cfg.limits.up_bps = Some(SEED_BPS);
    let session = TorrentSession::new(cfg).await.expect("seeder");
    session
        .add(&AddRequest {
            source: TorrentSource::File(torrent.clone()),
            output_dir: seed_root,
            only_files: None,
            peers: Vec::new(),
            metadata_timeout: Duration::from_secs(10),
            limits: ndm_torrent::Limits::default(),
        })
        .await
        .expect("seed add");
    for _ in 0..400 {
        if session.status(&hash).await.expect("st").phase == Phase::Finished {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let addr = session.listen_addr().expect("addr");
    Seed {
        session,
        torrent,
        hash,
        addr,
    }
}

struct Home {
    dir: tempfile::TempDir,
    children: Vec<Child>,
}

impl Home {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().expect("tmp"),
            children: Vec::new(),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn out(&self) -> PathBuf {
        self.path().join("out")
    }

    fn paths(&self) -> Paths {
        Paths::in_home(self.path())
    }

    fn ndm(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ndm"));
        for k in ["NDM_DB", "NDM_CACHE_DIR", "NDM_HOME", "NDM_TORRENT_NET"] {
            c.env_remove(k);
        }
        c.arg("--home")
            .arg(self.path())
            .arg("--no-cache")
            .arg("--checkpoint-interval-ms")
            .arg("40")
            .arg("--torrent-net")
            .arg("local");
        c
    }

    async fn run(&self, args: &[&str]) -> Output {
        let mut c = self.ndm();
        c.args(args);
        tokio::task::spawn_blocking(move || c.output().expect("run ndm"))
            .await
            .expect("join")
    }

    /// Start `ndm daemon` as a child of the test; returns its index.
    fn spawn_daemon(&mut self) -> usize {
        let child = self
            .ndm()
            .arg("daemon")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn daemon");
        self.children.push(child);
        self.children.len() - 1
    }

    fn kill_9(&mut self, i: usize) {
        let pid = self.children[i].id();
        let ok = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .expect("kill")
            .success();
        assert!(ok);
        let _ = self.children[i].wait();
    }

    async fn client(&self) -> Client {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match Client::connect(ClientConfig::new(&self.paths())).await {
                Ok(c) => return c,
                Err(e) if Instant::now() < deadline => {
                    assert!(
                        e.is_not_running() || matches!(e, ndm_client::ClientError::Token(_)),
                        "{e}"
                    );
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
                Err(e) => panic!("daemon did not come up: {e}"),
            }
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = self
            .ndm()
            .args(["daemon", "stop"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn index(info: &TorrentInfo, path: &str) -> u32 {
    info.files
        .iter()
        .find(|f| f.path == path)
        .expect(path)
        .index
}

async fn until(
    client: &Client,
    id: JobId,
    secs: u64,
    what: &str,
    mut f: impl FnMut(&JobView) -> bool,
) -> JobView {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let v = client.get_job(id).await.expect("get job");
        if f(&v) {
            return v;
        }
        if let JobState::Failed(e) = &v.state {
            panic!("the job failed while waiting for {what}: {e}");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}: {:?}",
            v.state
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_subset_survives_a_killed_daemon_and_ends_with_a_verified_receipt() {
    let mut home = Home::new();
    let sw = seeder(home.path()).await;
    home.spawn_daemon();
    let client = home.client().await;

    // The file list first (what the add dialog shows), then the job with a subset.
    let mut src = Source::torrent_file(&sw.torrent).expect("source");
    if let Source::Torrent { peers, .. } = &mut src {
        peers.push(sw.addr.to_string());
    }
    let info = client.inspect_torrent(&src).await.expect("inspect");
    assert_eq!(info.files.len(), 3);
    assert_eq!(info.info_hash, sw.hash);
    let (a, b, c) = (
        index(&info, "a.bin"),
        index(&info, "sub/b.bin"),
        index(&info, "c.txt"),
    );
    if let Source::Torrent { select, .. } = &mut src {
        *select = Some(vec![a, c]);
    }
    let mut req = JobRequest::to_dir(src, home.out());
    req.policy.hash = Some(true);
    let sub = client.submit(&req, false).await.expect("submit");
    assert!(sub.created);
    // The `.torrent` bytes are not echoed back to clients.
    assert!(matches!(
        &sub.job.request.source,
        Source::Torrent { metainfo: None, .. }
    ));
    let id = sub.job.id;

    // Mid-download: peers and per-file progress are visible through the API.
    let mid = until(&client, id, 30, "some progress", |v| {
        v.progress.bytes_done >= 150_000
    })
    .await;
    let before = mid.progress.bytes_done;
    assert!(before < 700_000, "{before}");
    let live = mid.progress.torrent.as_ref().expect("live torrent info");
    assert!(live.peers >= 1, "{live:?}");
    assert_eq!(live.file_done.len(), 3);
    let tinfo = mid.torrent.as_ref().expect("torrent info");
    assert_eq!(tinfo.selected_indices().len(), 2);
    assert!(!tinfo.files[b as usize].selected);
    assert!(!mid.progress.parts.is_empty());

    // kill -9: no chance to checkpoint or say goodbye.
    home.kill_9(0);
    drop(client);
    home.spawn_daemon();
    let client = home.client().await;
    let done = until(&client, id, 60, "the job to finish", |v| {
        v.state == JobState::Done
    })
    .await;

    // Receipt: hashes of exactly the selected files; resumed, not restarted.
    let r = done.receipt.expect("receipt");
    let t = r.torrent.expect("torrent receipt");
    assert_eq!(t.info_hash, sw.hash);
    assert_eq!(t.files.len(), 2);
    assert_eq!(r.size, (A + C) as u64);
    for f in &t.files {
        let bytes = content(&f.path);
        assert_eq!(f.sha256, sha256(&bytes), "{}", f.path);
        assert_eq!(
            f.blake3,
            blake3::hash(&bytes).to_hex().to_string(),
            "{}",
            f.path
        );
        assert_eq!(std::fs::read(&f.disk_path).expect("file"), bytes);
    }
    assert!(
        r.bytes_downloaded < (A + C) as u64 - before / 2,
        "fetched {} bytes after the restart, {before} were there before the kill",
        r.bytes_downloaded
    );
    let b_file = home.out().join("pack/sub/b.bin");
    // (Pieces shared with its neighbours leave some of it on disk, even its last bytes.)
    assert!(
        std::fs::read(&b_file).map_or(true, |got| got != content("sub/b.bin")),
        "the unselected file must not be complete"
    );

    // Not a seeding box: the daemon left the swarm when it finished.
    let mut peers = u32::MAX;
    for _ in 0..100 {
        peers = sw
            .session
            .status(&sw.hash)
            .await
            .expect("seeder")
            .live
            .peers;
        if peers == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(peers, 0, "the seeder still sees the daemon as a peer");

    // The CLI reads the same thing, and a repeat is "already downloaded".
    let o = home.run(&["files", &id.to_string()]).await;
    let text = stdout(&o);
    assert!(o.status.success(), "{text}");
    assert!(text.contains("a.bin") && text.contains("c.txt"), "{text}");
    assert!(text.contains("yes") && text.contains("no"), "{text}");
    let o = home.run(&["status", &id.to_string()]).await;
    assert!(stdout(&o).contains("done"), "{}", stdout(&o));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn selecting_more_files_while_it_runs_and_a_magnet_link_from_the_cli() {
    let mut home = Home::new();
    let sw = seeder(home.path()).await;
    home.spawn_daemon();
    let client = home.client().await;

    let magnet = format!("magnet:?xt=urn:btih:{}&dn=pack", sw.hash);
    let peer = sw.addr.to_string();
    let out = home.out();
    let o = home
        .run(&[
            "get",
            "--hash",
            &magnet,
            "--peer",
            &peer,
            "--select",
            "0",
            "-o",
            out.to_str().expect("utf8"),
            "--no-wait",
        ])
        .await;
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let id: JobId = stdout(&o).trim().parse().expect("job id");

    // Wait until the file list is known, then add everything else.
    let v = until(&client, id, 30, "the file list", |v| v.torrent.is_some()).await;
    let info = v.torrent.expect("info");
    assert_eq!(info.files.iter().filter(|f| f.selected).count(), 1);
    let all: Vec<String> = (0..3).map(|i| i.to_string()).collect();
    let o = home
        .run(&["files", &id.to_string(), "--select", &all.join(",")])
        .await;
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let done = until(&client, id, 90, "the job to finish", |v| {
        v.state == JobState::Done
    })
    .await;
    let t = done.receipt.expect("receipt").torrent.expect("torrent");
    assert_eq!(t.files.len(), 3);
    assert_eq!(
        t.files.iter().map(|f| f.size).sum::<u64>(),
        (A + B + C) as u64
    );
    for f in &t.files {
        assert_eq!(f.sha256, sha256(&content(&f.path)), "{}", f.path);
    }
    // A finished job has nothing more to get.
    let err = client
        .select_files(id, &[0], None)
        .await
        .expect_err("conflict");
    assert!(err.to_string().contains("already there"), "{err}");

    // Deleting the job with its data removes the torrent's own folder (not the destination).
    assert!(home.out().join("pack/a.bin").exists());
    let gone = client
        .delete_with(id, ndm_client::DeleteMode::Permanent)
        .await
        .expect("delete");
    assert_eq!(gone.file, ndm_client::FileFate::Deleted);
    assert!(!home.out().join("pack").exists());
    assert!(home.out().exists(), "the destination folder itself stays");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ndm_limit_sets_and_shows_the_limits_of_a_running_torrent() {
    let mut home = Home::new();
    let sw = seeder(home.path()).await;
    home.spawn_daemon();
    let client = home.client().await;
    let mut src = Source::torrent_file(&sw.torrent).expect("source");
    if let Source::Torrent { peers, .. } = &mut src {
        peers.push(sw.addr.to_string());
    }
    let req = JobRequest::to_dir(src, home.out());
    let id = client.submit(&req, false).await.expect("submit").job.id;
    until(&client, id, 30, "a running torrent", |v| {
        v.progress.torrent.is_some()
    })
    .await;
    let short = &id.to_string()[..8];

    let out = home
        .run(&["limit", short, "--down", "2M", "--up", "500K"])
        .await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let policy = client.get_job(id).await.expect("job").request.policy;
    assert_eq!(policy.max_bytes_per_sec, Some(2 << 20));
    assert_eq!(policy.max_up_bytes_per_sec, Some(500 << 10));
    // A limit left out stays as it is; `off` removes one.
    let out = home.run(&["limit", short, "--down", "off"]).await;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let policy = client.get_job(id).await.expect("job").request.policy;
    assert_eq!(policy.max_bytes_per_sec, None);
    assert_eq!(policy.max_up_bytes_per_sec, Some(500 << 10));
    let shown = stdout(&home.run(&["limit", short]).await);
    assert!(
        shown.contains("download no limit") && shown.contains("upload"),
        "{shown}"
    );
    // Below what a torrent can be limited to: refused, with the reason, and nothing changes.
    let out = home.run(&["limit", short, "--down", "1000"]).await;
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("at least 16384"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        client
            .get_job(id)
            .await
            .expect("job")
            .request
            .policy
            .max_bytes_per_sec,
        None
    );
    until(&client, id, 60, "the job to finish", |v| {
        v.state == JobState::Done
    })
    .await;
}

/// Start a torrent with only `files`, wait until it is done.
async fn finished_with(
    home: &Home,
    client: &Client,
    sw: &Seed,
    files: &[&str],
    limit: Option<u64>,
) -> JobId {
    let mut src = Source::torrent_file(&sw.torrent).expect("source");
    let info = client.inspect_torrent(&src).await.expect("inspect");
    if let Source::Torrent { peers, select, .. } = &mut src {
        peers.push(sw.addr.to_string());
        *select = Some(files.iter().map(|f| index(&info, f)).collect());
    }
    let mut req = JobRequest::to_dir(src, home.out());
    req.policy.max_bytes_per_sec = limit;
    let id = client.submit(&req, false).await.expect("submit").job.id;
    until(client, id, 60, "the first files", |v| {
        v.state == JobState::Done
    })
    .await;
    id
}

fn names(v: &JobView) -> Vec<String> {
    let t = v.receipt.as_ref().and_then(|r| r.torrent.as_ref());
    let mut n: Vec<_> = t
        .expect("receipt")
        .files
        .iter()
        .map(|f| f.path.clone())
        .collect();
    n.sort();
    n
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finished_torrent_can_get_its_other_files() {
    let mut home = Home::new();
    let sw = seeder(home.path()).await;
    home.spawn_daemon();
    let client = home.client().await;
    let id = finished_with(&home, &client, &sw, &["c.txt"], None).await;
    let v = client.get_job(id).await.expect("job");
    let info = v.torrent.clone().expect("files");
    assert_eq!(info.files.len(), 3, "the other files are still listed");

    // Only the new file is named; the one that is there stays.
    let (a, c) = (index(&info, "a.bin"), index(&info, "c.txt"));
    let e = client
        .select_files(id, &[c], None)
        .await
        .expect_err("nothing new");
    assert!(e.to_string().contains("already there"), "{e}");
    let v = client.select_files(id, &[a], None).await.expect("add");
    assert_ne!(v.state, JobState::Done);
    let v = until(&client, id, 60, "the added file", |v| {
        v.state == JobState::Done
    })
    .await;
    assert_eq!(names(&v), ["a.bin", "c.txt"]);
    assert_eq!(
        std::fs::read(home.out().join("pack/a.bin")).expect("a"),
        content("a.bin")
    );
    assert_eq!(
        std::fs::read(home.out().join("pack/c.txt")).expect("c"),
        content("c.txt")
    );
    let fetched = v.receipt.expect("receipt").bytes_downloaded;
    assert!(
        fetched < (A + C / 2) as u64,
        "c.txt was not fetched again: {fetched}"
    );

    // The same torrent added again, all of it: the same job gets the rest.
    let mut src = Source::torrent_file(&sw.torrent).expect("source");
    if let Source::Torrent { peers, .. } = &mut src {
        peers.push(sw.addr.to_string());
    }
    let again = client
        .submit(&JobRequest::to_dir(src, home.out()), false)
        .await
        .expect("again");
    assert_eq!((again.job.id, again.created), (id, false));
    let v = until(&client, id, 60, "everything", |v| v.state == JobState::Done).await;
    assert_eq!(names(&v).len(), 3);
}

/// Changing one's mind about added files never costs the finished ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopping_added_files_keeps_the_finished_ones() {
    let mut home = Home::new();
    let sw = seeder(home.path()).await;
    home.spawn_daemon();
    let client = home.client().await;
    let id = finished_with(&home, &client, &sw, &["c.txt"], Some(64 * 1024)).await;
    let info = client
        .get_job(id)
        .await
        .expect("job")
        .torrent
        .expect("files");
    let a = index(&info, "a.bin");
    let have = |f: &str| home.out().join("pack").join(f).exists();

    client.select_files(id, &[a], None).await.expect("add");
    until(&client, id, 30, "the start", |v| {
        v.state == JobState::Transferring && have("a.bin")
    })
    .await;
    let v = client.cancel(id).await.expect("cancel");
    assert_eq!(v.state, JobState::Done, "finished, as it was before");
    assert_eq!(names(&v), ["c.txt"]);
    assert!(
        !v.torrent
            .expect("files")
            .files
            .iter()
            .any(|f| f.index == a && f.selected)
    );
    assert!(have("c.txt") && !have("a.bin"));

    client
        .select_files(id, &[a], None)
        .await
        .expect("add again");
    until(&client, id, 30, "the start", |v| {
        v.state == JobState::Transferring && have("a.bin")
    })
    .await;
    client.pause(id).await.expect("pause");
    client.delete(id).await.expect("remove from the list");
    assert!(have("c.txt"), "a finished file must survive");
    assert!(!have("a.bin"));
    assert_eq!(
        std::fs::read(home.out().join("pack/c.txt")).expect("c"),
        content("c.txt")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_marked_first_come_first() {
    let mut home = Home::new();
    let sw = seeder(home.path()).await;
    home.spawn_daemon();
    let client = home.client().await;
    let mut src = Source::torrent_file(&sw.torrent).expect("source");
    let info = client.inspect_torrent(&src).await.expect("inspect");
    // Last in the torrent's own order.
    let last = info.files.last().expect("files").clone();
    if let Source::Torrent { peers, first, .. } = &mut src {
        peers.push(sw.addr.to_string());
        first.push(last.index);
    }
    let mut req = JobRequest::to_dir(src, home.out());
    req.policy.max_bytes_per_sec = Some(512 * 1024);
    let id = client.submit(&req, false).await.expect("submit").job.id;
    let done = |v: &JobView, i: u32| {
        let t = v.progress.torrent.as_ref();
        t.and_then(|t| t.file_done.get(i as usize).copied())
            .unwrap_or(0)
    };
    let v = until(&client, id, 60, "the first file", |v| {
        done(v, last.index) >= last.size
    })
    .await;
    let total: u64 = info.files.iter().map(|f| f.size).sum();
    assert_eq!(
        v.progress.total,
        Some(total),
        "progress is that of all files"
    );
    let others: u64 = info
        .files
        .iter()
        .filter(|f| f.index != last.index)
        .map(|f| done(&v, f.index))
        .sum();
    assert!(
        others < (total - last.size) / 2,
        "{others} of the others came along"
    );
    client.set_limits(id, None, None).await.expect("no limit");
    let v = until(&client, id, 60, "the rest", |v| v.state == JobState::Done).await;
    assert_eq!(names(&v).len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_video_in_a_torrent_plays_while_it_downloads() {
    let mut home = Home::new();
    let film = data(9, 3_000_000);
    let files = [
        ("extras.bin", data(8, 1_000_000)),
        ("film.mkv", film.clone()),
    ];
    let sw = seeder_of(home.path(), &files).await;
    home.spawn_daemon();
    let client = home.client().await;
    let mut src = Source::torrent_file(&sw.torrent).expect("source");
    if let Source::Torrent { peers, .. } = &mut src {
        peers.push(sw.addr.to_string());
    }
    let mut req = JobRequest::to_dir(src, home.out());
    req.policy.max_bytes_per_sec = Some(400 * 1024);
    let id = client.submit(&req, false).await.expect("submit").job.id;
    until(&client, id, 30, "the start", |v| {
        v.state == JobState::Transferring && v.torrent.is_some()
    })
    .await;
    let l = client.play(id, None).await.expect("play");
    assert_eq!(l.name, "film.mkv", "the video, not the extras");
    let url = l.url.clone();
    // The second half, although it comes last in the torrent.
    let got = tokio::task::spawn_blocking(move || {
        let range = "2000000-2099999";
        Command::new("curl")
            .args(["-s", "--noproxy", "*", "-r", range, &url])
            .output()
    });
    let got = got.await.expect("join").expect("curl").stdout;
    assert!(got == film[2_000_000..2_100_000], "{} bytes", got.len());
    let v = client.get_job(id).await.expect("job");
    assert_eq!(
        v.state,
        JobState::Transferring,
        "too fast to prove anything"
    );
    let o = home.run(&["play", &id.to_string(), "--link"]).await;
    assert_eq!(stdout(&o).trim(), l.url);
}
