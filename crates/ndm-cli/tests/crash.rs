//! Crash harness: run the real `ndm` binary against the fixture server, kill
//! it with SIGKILL at random points (including during resolve, transfer,
//! verification and materialisation), restart, and require that the finished
//! file is byte-exact, that no stray part files remain, and that the cache
//! index agrees with the files on disk.
//!
//! - `crash_short` runs ~10 iterations as part of the normal test run.
//! - `crash_long` (`--ignored`) runs `NDM_CRASH_ITERS` (default 200).
//! - `NDM_CRASH_SEED` makes a run reproducible (the seed is always printed).
//!
//! ```text
//! NDM_CRASH_ITERS=200 cargo test -p ndm-cli --test crash crash_long -- --ignored --nocapture
//! ```
#![allow(missing_docs)]

#[path = "../../ndm-engine/tests/common/mod.rs"]
mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::{Behavior, Fixture, pattern, sha256_hex};
use ndm_store::Store;
use ndm_types::JobState;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }
}

#[derive(Clone, Copy)]
struct GetArgs<'a> {
    db: &'a Path,
    out: &'a Path,
    cache: Option<(&'a Path, &'a str)>,
    url: &'a str,
    sha: &'a str,
    conns: u64,
    ckpt_ms: u64,
    hash_block: u64,
    /// Stretches the materialisation window so kills can land in it.
    materialise_delay_ms: u64,
}

fn ndm_get(a: &GetArgs<'_>) -> Command {
    let GetArgs {
        db,
        out,
        cache,
        url,
        sha,
        conns,
        ckpt_ms,
        hash_block,
        materialise_delay_ms,
    } = *a;
    let mut c = Command::new(env!("CARGO_BIN_EXE_ndm"));
    for k in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "NO_PROXY",
        "no_proxy",
        "NDM_HOME",
    ] {
        c.env_remove(k);
    }
    c.arg("--no-daemon")
        .arg("--db")
        .arg(db)
        .arg("--checkpoint-interval-ms")
        .arg(ckpt_ms.to_string())
        .arg("--hash-block")
        .arg(hash_block.to_string())
        .arg("--debug-materialise-delay-ms")
        .arg(materialise_delay_ms.to_string());
    match cache {
        Some((dir, mode)) => {
            c.arg("--cache-dir").arg(dir).arg("--cache-mode").arg(mode);
        }
        None => {
            c.arg("--no-cache");
        }
    }
    c.arg("get")
        .arg(url)
        .arg("-o")
        .arg(out)
        .arg("-c")
        .arg(conns.to_string())
        .arg("--sha256")
        .arg(sha)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}

/// What the database says about the (single) job after a kill.
fn describe(db: &Path) -> String {
    let Ok(store) = Store::open(db) else {
        return "db-unreadable".into();
    };
    let Ok(jobs) = store.list_jobs() else {
        return "no-jobs-table".into();
    };
    let Some(j) = jobs.first() else {
        return "no-job-yet".into();
    };
    let tag = j.state.tag();
    match j.state {
        JobState::Transferring => {
            let done: u64 = store
                .load_segments(j.id)
                .map(|s| s.iter().map(|r| r.done).sum())
                .unwrap_or(0);
            let hashed = store.load_hash_checkpoint(j.id).ok().flatten().is_some();
            format!(
                "transferring({}{})",
                if done == 0 { "0 bytes" } else { "some bytes" },
                if hashed { ", hash ckpt" } else { "" }
            )
        }
        _ => tag.to_string(),
    }
}

async fn wait_for_exit(child: &mut Child, limit: Duration) -> Option<std::process::ExitStatus> {
    let start = Instant::now();
    loop {
        if let Ok(Some(st)) = child.try_wait() {
            return Some(st);
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn run_harness(iters: usize, seed: u64, max_kills: u64) -> BTreeMap<String, usize> {
    eprintln!("crash harness: {iters} iterations, seed {seed}");
    let mut rng = Rng(seed | 1);
    let mut histogram: BTreeMap<String, usize> = BTreeMap::new();
    let mut resumed_with_reuse = 0usize;
    let mut survived_kill = 0usize;
    let bump = |h: &mut BTreeMap<String, usize>, k: String| *h.entry(k).or_default() += 1;

    for i in 0..iters {
        let size = rng.range(1 << 20, 5 << 20) as usize;
        let conns = rng.range(1, 6);
        let delay_ms = rng.range(3, 10);
        let data = pattern(size, rng.next());
        let expected = sha256_hex(&data);
        let fx = Fixture::start(
            vec![data.clone()],
            Behavior {
                chunk: 16 * 1024,
                chunk_delay: Duration::from_millis(delay_ms),
                ..Behavior::default()
            },
        )
        .await;
        let dir = tempfile::tempdir().expect("tmp");
        let (db, out, cache_dir) = (
            dir.path().join("ndm.db"),
            dir.path().join("out"),
            dir.path().join("cache"),
        );
        let mode = match i % 3 {
            0 => Some("on"),
            1 => None,
            _ => Some("off"),
        };
        let cache = mode.map(|m| (cache_dir.as_path(), m));
        let url = fx.url("/file");
        let args = GetArgs {
            db: &db,
            out: &out,
            cache,
            url: &url,
            sha: &expected,
            conns,
            ckpt_ms: rng.range(30, 300),
            hash_block: 1 << rng.range(16, 20),
            // A third of the runs spend a while in materialisation.
            materialise_delay_ms: if rng.range(0, 2) == 0 {
                rng.range(40, 250)
            } else {
                0
            },
        };
        let label =
            format!("iteration {i} (seed {seed}, size {size}, conns {conns}, cache {mode:?})");

        // Rough duration of an uninterrupted download, to aim the kills.
        let est_ms = (size as u64 * delay_ms * 1000) / (conns * 16 * 1024) / 1000 + 60;
        let kills = rng.range(1, max_kills);
        let mut resumed_after_progress = false;
        for _ in 0..kills {
            let mut child = ndm_get(&args).spawn().expect("spawn ndm");
            // 30% of kills aim at the very end (verify / materialise), the rest anywhere.
            let wait = if rng.range(0, 99) < 30 {
                est_ms * 9 / 10 + rng.range(0, est_ms / 5 + args.materialise_delay_ms + 30)
            } else {
                rng.range(0, est_ms + 40)
            };
            tokio::time::sleep(Duration::from_millis(wait)).await;
            if let Ok(Some(_)) = child.try_wait() {
                survived_kill += 1;
                bump(&mut histogram, "finished before the kill".into());
                continue;
            }
            child.kill().expect("SIGKILL");
            let _ = child.wait();
            let what = describe(&db);
            if what.starts_with("transferring(some") {
                resumed_after_progress = true;
            }
            bump(&mut histogram, what);
        }

        // Final run: must complete and verify.
        let mut child = ndm_get(&args).spawn().expect("spawn ndm");
        let status = wait_for_exit(&mut child, Duration::from_secs(120)).await;
        assert!(
            status.is_some_and(|s| s.success()),
            "{label}: final run failed ({status:?})"
        );

        // Verification.
        let files: Vec<_> = std::fs::read_dir(&out)
            .expect("out dir")
            .flatten()
            .map(|e| e.path())
            .collect();
        assert_eq!(
            files.len(),
            1,
            "{label}: stray files in the output dir: {files:?}"
        );
        let got = std::fs::read(&files[0]).expect("read output");
        assert_eq!(sha256_hex(&got), expected, "{label}: CORRUPT OUTPUT");
        assert_eq!(got.len(), size, "{label}: wrong size");

        let store = Store::open(&db).expect("reopen db");
        let jobs = store.list_jobs().expect("jobs");
        assert_eq!(
            jobs.len(),
            1,
            "{label}: expected exactly one job, got {}",
            jobs.len()
        );
        assert_eq!(jobs[0].state, JobState::Done, "{label}");
        let receipt = store
            .get_receipt(jobs[0].id)
            .expect("receipt")
            .expect("some");
        assert_eq!(receipt.sha256, expected, "{label}");
        assert_eq!(
            receipt.blake3,
            blake3::hash(&data).to_hex().to_string(),
            "{label}"
        );
        if resumed_after_progress && receipt.bytes_downloaded < size as u64 {
            resumed_with_reuse += 1;
        }
        assert!(
            store
                .load_segments(jobs[0].id)
                .expect("segments")
                .is_empty(),
            "{label}: segments left behind"
        );
        // The cache index and the files agree.
        if mode.is_some() {
            let tmp = cache_dir.join("tmp");
            let leftovers = std::fs::read_dir(&tmp)
                .map(|d| d.flatten().count())
                .unwrap_or(0);
            assert_eq!(
                leftovers, 0,
                "{label}: part files left in the cache tmp dir"
            );
            for b in store.list_blobs().expect("blobs") {
                let bytes = std::fs::read(&b.path)
                    .unwrap_or_else(|e| panic!("{label}: indexed blob {} missing: {e}", b.path));
                assert_eq!(
                    blake3::hash(&bytes).to_hex().to_string(),
                    b.digest,
                    "{label}: blob content does not match its address"
                );
            }
        }
        drop(store);
        drop(fx);
    }
    eprintln!("kill points (state in the DB right after SIGKILL):");
    for (k, v) in &histogram {
        eprintln!("  {v:>5}  {k}");
    }
    eprintln!(
        "{iters} iterations OK; {resumed_with_reuse} resumed runs reused checkpointed bytes; {survived_kill} runs finished before their kill"
    );
    histogram
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn seed() -> u64 {
    env_u64(
        "NDM_CRASH_SEED",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crash_short() {
    run_harness(env_u64("NDM_CRASH_ITERS_SHORT", 8) as usize, seed(), 2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "long: run with --ignored (NDM_CRASH_ITERS, default 200)"]
async fn crash_long() {
    run_harness(env_u64("NDM_CRASH_ITERS", 200) as usize, seed(), 3).await;
}
