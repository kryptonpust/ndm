//! `ndm get --all-devices` with three real daemons, each on an internet line of its own: a
//! proxy with a limited speed. The address is one that exists nowhere else, so nothing can
//! leave this computer, and each daemon has a home directory of its own.
#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used)]
#![cfg(unix)]

#[path = "../../ndm-swarm/tests/common/server.rs"]
mod server;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use ndm_swarm::Throttle;
use server::Server;
use url::Url;

const URL: &str = "http://files.test/file.bin";
const MIB: usize = 1 << 20;

struct Pc {
    home: tempfile::TempDir,
    proxy: String,
}

impl Pc {
    fn new(proxy: &Url) -> Self {
        Self {
            home: tempfile::tempdir().expect("tmp"),
            proxy: proxy.origin().ascii_serialization(),
        }
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ndm"));
        // Nothing of the person who runs the tests: no settings, no download folder.
        for (k, _) in std::env::vars_os() {
            let k = k.to_string_lossy().into_owned();
            if k.starts_with("NDM_") || k.starts_with("XDG_") || k.to_lowercase().contains("proxy")
            {
                c.env_remove(k);
            }
        }
        c.env("HOME", self.home.path());
        c.env("http_proxy", &self.proxy)
            .env("https_proxy", &self.proxy);
        c.env(
            "RUST_LOG",
            "ndm_together=debug,ndm_swarm=debug,ndm_mesh=info",
        );
        c.args(["--mesh-net", "loopback", "--torrent-net", "off", "--home"]);
        c.arg(self.dir("ndm")).args(args);
        c.current_dir(self.home.path());
        c
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let o = self.cmd(args).output().expect("run");
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, out, err) = self.run(args);
        assert_eq!(code, 0, "ndm {args:?}\n{out}\n{err}");
        out
    }

    fn start(&self, args: &[&str]) -> (Child, BufReader<std::process::ChildStdout>) {
        let mut child = self
            .cmd(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn");
        let out = BufReader::new(child.stdout.take().expect("stdout"));
        (child, out)
    }

    /// Nothing kept for others is left.
    fn is_clean(&self) {
        let dir = self.dir("ndm/cache/together");
        let left = || std::fs::read_dir(&dir).expect("made at the start").count();
        for _ in 0..100 {
            if left() == 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("{} left in {}", left(), dir.display());
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let logs = std::fs::read_dir(self.dir("ndm/logs"));
            for f in logs.into_iter().flatten().flatten() {
                eprintln!("{}", std::fs::read_to_string(f.path()).unwrap_or_default());
            }
        }
        let _ = self.cmd(&["daemon", "stop"]).output();
    }
}

fn line_with(from: &mut impl BufRead, what: &str) -> String {
    let mut line = String::new();
    loop {
        line.clear();
        assert!(from.read_line(&mut line).expect("read") > 0, "no {what:?}");
        if line.contains(what) {
            return line.trim().to_owned();
        }
    }
}

fn pair(existing: &Pc, new: &Pc, name: &str) {
    let (mut a, mut a_out) = existing.start(&["devices", "pair", "--name", "pc"]);
    let line = line_with(&mut a_out, "ndm-pair-1:");
    let code = line.split_whitespace().last().expect("code").to_owned();
    let (mut b, mut b_out) = new.start(&["devices", "join", "-", "--name", name]);
    writeln!(b.stdin.take().expect("stdin"), "{code}").expect("write");
    line_with(&mut b_out, "Compare");
    line_with(&mut a_out, "wants to join");
    writeln!(a.stdin.take().expect("stdin"), "y").expect("write");
    line_with(&mut a_out, "paired with");
    line_with(&mut b_out, "paired with");
    assert!(a.wait().expect("a").success() && b.wait().expect("b").success());
}

fn data(len: usize) -> bytes::Bytes {
    let mut v = vec![0; len];
    let mut h = blake3::Hasher::new();
    h.update(b"e2e").finalize_xof().fill(&mut v);
    v.into()
}

/// The one file, through a line with this speed in MiB/s.
async fn line(data: &bytes::Bytes, speed: usize) -> (Arc<Server>, Url) {
    let mut s = Server::new(data.clone());
    s.delay = Duration::from_millis(30);
    let agent = format!("ndm/{}", env!("CARGO_PKG_VERSION"));
    s.lines.insert(agent, Throttle::new((speed * MIB) as u64));
    s.start().await
}

fn saved(out: &str, data: &[u8], below: &Path) {
    let path = PathBuf::from(out.lines().next().expect("path"));
    // On a Mac the folder for temporary files is behind a link.
    let real = |p: &Path| p.canonicalize().expect("there");
    assert!(real(&path).starts_with(real(below)), "{}", path.display());
    assert!(std::fs::read(&path).expect("file") == data, "other bytes");
    let beside = std::fs::read_dir(path.parent().expect("dir")).expect("dir");
    assert_eq!(beside.count(), 1, "nothing else is left there");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_computers_download_one_file() {
    let bytes = data(200 * MIB + 4321);
    let speed = 8;
    let mut lines = Vec::new();
    for _ in 0..3 {
        lines.push(line(&bytes, speed).await);
    }
    let sent = {
        let s: Vec<_> = lines.iter().map(|l| l.0.clone()).collect();
        move || -> Vec<u64> { s.iter().map(|s| s.sent.load(Ordering::Relaxed)).collect() }
    };
    tokio::task::spawn_blocking(move || {
        let [pc, phone, laptop] = [0, 1, 2].map(|i| Pc::new(&lines[i].1));
        // One of the three does not exist for the first one yet.
        let (code, _, err) = pc.run(&["get", URL, "--with", "phone"]);
        assert!(code != 0 && err.contains("no other device"), "{err}");
        pair(&pc, &phone, "phone");
        pair(&pc, &laptop, "laptop");
        for (p, name) in [(&pc, "fibre"), (&phone, "5g"), (&laptop, "office")] {
            let s = p.ok(&["devices", "settings", "--line", name]);
            assert!(s.contains("assist   on") && s.contains(name), "{s}");
        }
        let (code, _, err) = pc.run(&["get", URL, "--with", "phone,nobody"]);
        assert!(code != 0 && err.contains("nobody"), "{err}");

        let began = Instant::now();
        let out = pc.ok(&["get", URL, "-o", "alone"]);
        let alone = began.elapsed();
        saved(&out, &bytes, &pc.dir("alone"));
        let before = sent();
        assert_eq!(before[1..], [0, 0], "nobody helped with that one");

        let began = Instant::now();
        let out = pc.ok(&["get", URL, "-o", "all", "--all-devices"]);
        let together = began.elapsed();
        saved(&out, &bytes, &pc.dir("all"));
        let now = sent();
        eprintln!("alone {alone:?}, together {together:?}, sent {before:?} then {now:?}\n{out}");
        for name in ["pc (this one)", "phone:", "laptop:"] {
            assert!(out.contains(&format!("device  {name}")), "{out}");
        }
        assert!(
            now[1] > 20 * MIB as u64 && now[2] > 20 * MIB as u64,
            "{now:?}"
        );
        let total: u64 = now.iter().sum::<u64>() - before.iter().sum::<u64>();
        assert!(total < bytes.len() as u64 * 5 / 4, "{total}");
        assert!(
            together < alone.mul_f64(0.85),
            "{alone:?} alone, {together:?}"
        );
        for p in [&phone, &laptop] {
            p.is_clean();
            let log = p.ok(&["devices", "log"]);
            assert!(
                log.contains("help") && log.contains("files.test/file.bin"),
                "{log}"
            );
        }

        // The daemon is stopped in the middle, and goes on when it is started again.
        let id = pc.ok(&["get", URL, "-o", "again", "--with", "laptop", "--no-wait"]);
        let id = &id.trim()[..8];
        let status = || pc.ok(&["status", id]);
        for _ in 0..600 {
            if status().contains("device  laptop") {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_secs(3));
        pc.ok(&["daemon", "stop"]);
        laptop.is_clean();
        pc.ok(&["list"]);
        for _ in 0..1200 {
            if status().contains("state   done") {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let s = status();
        assert!(
            s.contains("state   done") && s.contains("device  laptop"),
            "{s}"
        );
        assert!(!s.contains("device  phone"), "it was not asked: {s}");
        let file = std::fs::read_dir(pc.dir("again")).expect("dir").next();
        let file = file.expect("file").expect("file").path();
        saved(&file.to_string_lossy(), &bytes, &pc.dir("again"));
        laptop.is_clean();
    })
    .await
    .expect("join");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pausing_and_removing_leaves_nothing_behind() {
    let bytes = data(300 * MIB);
    let lines = [line(&bytes, 8).await, line(&bytes, 8).await];
    tokio::task::spawn_blocking(move || {
        let [pc, phone] = [0, 1].map(|i| Pc::new(&lines[i].1));
        pair(&pc, &phone, "phone");
        pc.ok(&["devices", "settings", "--line", "fibre"]);
        phone.ok(&["devices", "settings", "--line", "5g"]);
        let id = pc.ok(&[
            "get",
            URL,
            "-o",
            "out",
            "--all-devices",
            "--no-wait",
            "--force",
        ]);
        let id = &id.trim()[..8];
        let status = || pc.ok(&["status", id]);
        let helps = || {
            for _ in 0..600 {
                if status().contains("device  phone") {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            panic!("{}", status());
        };
        let files = |ending: &str| {
            let mut n = 0;
            for dir in [pc.dir("out"), pc.dir("ndm/cache/tmp")] {
                for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                    n += usize::from(f.file_name().to_string_lossy().ends_with(ending));
                }
            }
            n
        };
        helps();
        let s = pc.ok(&["pause", id]);
        assert!(s.contains("paused") && !s.contains(" 0 B"), "{s}");
        assert!(status().contains("device  phone"), "still on record");
        phone.is_clean();
        assert_eq!((files(".part"), files(".swarm")), (1, 1));
        pc.ok(&["resume", id, "--no-wait"]);
        std::thread::sleep(Duration::from_secs(5));
        pc.ok(&["cancel", id]);
        phone.is_clean();
        pc.ok(&["rm", id]);
        assert_eq!((files(".part"), files(".swarm")), (0, 0));
        assert_eq!(files(""), 0, "nothing at all");
    })
    .await
    .expect("join");
}

/// `ndm helpers` for a download that was begun without them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_choice_changes_while_it_runs_and_while_it_is_paused() {
    let bytes = data(240 * MIB + 77);
    let lines = [line(&bytes, 8).await, line(&bytes, 8).await];
    let servers = [lines[0].0.clone(), lines[1].0.clone()];
    let sent = move |i: usize| servers[i].sent.load(Ordering::Relaxed);
    let mib = |n: usize| (n * MIB) as u64;
    tokio::task::spawn_blocking(move || {
        let [pc, phone] = [0, 1].map(|i| Pc::new(&lines[i].1));
        pair(&pc, &phone, "phone");
        pc.ok(&["devices", "settings", "--line", "fibre"]);
        phone.ok(&["devices", "settings", "--line", "5g"]);
        let until = |what: &str, is: &dyn Fn() -> bool| {
            for _ in 0..600 {
                if is() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            panic!("never: {what}");
        };
        let id = pc.ok(&["get", URL, "-o", "out", "--no-wait"]);
        let id = &id.trim()[..8];
        let status = || pc.ok(&["status", id]);
        until("it runs", &|| sent(0) > mib(24));
        assert_eq!(sent(1), 0, "nobody was asked");

        // While it runs.
        pc.ok(&["helpers", id, "--all"]);
        until("phone helps", &|| sent(1) > mib(16));
        assert!(status().contains("device  phone"), "{}", status());

        // While it is paused: off, and it goes on alone.
        pc.ok(&["pause", id]);
        phone.is_clean();
        pc.ok(&["helpers", id, "--none"]);
        assert!(status().contains("state   paused"), "{}", status());
        let theirs = sent(1);
        let ours = sent(0);
        pc.ok(&["resume", id, "--no-wait"]);
        until("it goes on alone", &|| sent(0) > ours + mib(24));
        assert_eq!(sent(1), theirs, "phone was let go");

        // While it is paused: on again.
        pc.ok(&["pause", id]);
        pc.ok(&["helpers", id, "--with", "phone"]);
        assert!(status().contains("state   paused"), "{}", status());
        pc.ok(&["resume", id, "--no-wait"]);
        until("phone helps again", &|| sent(1) > theirs + mib(8));
        until("it is done", &|| status().contains("state   done"));

        let file = std::fs::read_dir(pc.dir("out")).expect("dir").next();
        let file = file.expect("file").expect("file").path();
        saved(&file.to_string_lossy(), &bytes, &pc.dir("out"));
        let total = sent(0) + sent(1);
        assert!(total < bytes.len() as u64 * 3 / 2, "{total}");
        phone.is_clean();
        let (code, _, _) = pc.run(&["helpers", id, "--none"]);
        assert_ne!(code, 0, "it is finished");
    })
    .await
    .expect("join");
}
