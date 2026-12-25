//! Transfer benchmark: the engine against a local server that misbehaves on purpose.
//!
//! ```text
//! cargo run --release -p ndm-engine --example bench -- [--runs N] [--only NAME] [--compare] [--hash] [--video]
//! ```
//!
//! `--video` names the file `.mkv`, which NDM then fetches in order (as with `--hash`).
//!
//! Every scenario serves the same generated file and checks its SHA-256, so a fast but
//! wrong download is an error, not a result. It is a loopback test: it times the
//! scheduler, not an internet connection. `--compare` also times
//! `curl` (one connection) and `aria2c` (as many as NDM), which must be installed.
#![allow(clippy::print_stdout, clippy::expect_used, clippy::unwrap_used)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Response, StatusCode, header};
use axum::routing::any;
use bytes::Bytes;
use ndm_engine::{Engine, EngineConfig, JobOutcome, Progress};
use ndm_store::Store;
use ndm_types::JobRequest;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const MB: usize = 1 << 20;
const CHUNK: usize = 32 * 1024;

/// How the server treats body number `n` (0 = the first body of 4 KiB or more).
#[derive(Clone, Copy)]
struct Plan {
    /// Bytes per second; 0 = unlimited.
    rate: usize,
    /// Go silent for good after this many bytes.
    stall_after: Option<usize>,
}

struct Scenario {
    name: &'static str,
    what: &'static str,
    size: usize,
    connections: u32,
    plan: fn(usize) -> Plan,
    /// Time from request to first byte.
    delay_ms: u64,
    /// Answer 503 to more simultaneous bodies than this.
    max_conns: Option<usize>,
}

const fn rate(rate: usize) -> Plan {
    Plan {
        rate,
        stall_after: None,
    }
}

const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "fast",
        what: "no limits",
        size: 512 * MB,
        connections: 8,
        plan: |_| rate(0),
        max_conns: None,
        delay_ms: 0,
    },
    Scenario {
        name: "even",
        what: "every connection 4 MB/s",
        size: 64 * MB,
        connections: 8,
        plan: |_| rate(4 * MB),
        max_conns: None,
        delay_ms: 0,
    },
    Scenario {
        name: "uneven",
        what: "every 4th connection 16x slower",
        size: 64 * MB,
        connections: 8,
        plan: |n| rate(if n % 4 == 0 { MB / 4 } else { 4 * MB }),
        max_conns: None,
        delay_ms: 0,
    },
    Scenario {
        name: "stall",
        what: "2 of the first 8 connections go silent",
        size: 64 * MB,
        connections: 8,
        plan: |n| Plan {
            rate: 4 * MB,
            stall_after: (n == 2 || n == 7).then_some(MB),
        },
        max_conns: None,
        delay_ms: 0,
    },
    Scenario {
        name: "slow-tail",
        what: "small file, first connection 80x slower",
        size: 7 * MB,
        connections: 4,
        plan: |n| rate(if n == 0 { 50 * 1024 } else { 4 * MB }),
        max_conns: None,
        delay_ms: 0,
    },
    Scenario {
        name: "two-only",
        what: "server refuses more than 2 connections",
        size: 32 * MB,
        connections: 8,
        plan: |_| rate(8 * MB),
        max_conns: Some(2),
        delay_ms: 0,
    },
    Scenario {
        name: "far",
        what: "every connection 8 MB/s, 100 ms away",
        size: 512 * MB,
        connections: 8,
        plan: |_| rate(8 * MB),
        max_conns: None,
        delay_ms: 100,
    },
    Scenario {
        name: "long",
        what: "every connection 4 MB/s, 50 ms away (only with --only long)",
        size: 2048 * MB,
        connections: 8,
        plan: |_| rate(4 * MB),
        max_conns: None,
        delay_ms: 50,
    },
];

struct Lab {
    data: Bytes,
    plan: fn(usize) -> Plan,
    max_conns: Option<usize>,
    delay_ms: u64,
    bodies: AtomicUsize,
    /// Bytes handed to connections, wanted or not.
    served: Arc<AtomicUsize>,
    live: Arc<AtomicUsize>,
}

struct Live(Arc<AtomicUsize>);
impl Drop for Live {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn serve(State(lab): State<Arc<Lab>>, method: Method, headers: HeaderMap) -> Response<Body> {
    let len = lab.data.len();
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .and_then(|(a, b)| {
            let a: usize = a.parse().ok()?;
            let b = if b.is_empty() {
                len - 1
            } else {
                b.parse().ok()?
            };
            (a < len && a <= b).then(|| (a, b.min(len - 1) + 1))
        });
    let (from, to) = range.unwrap_or((0, len));
    let mut resp = Response::builder()
        .header(header::ETAG, "\"bench\"")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, to - from);
    if range.is_some() {
        resp = resp.status(StatusCode::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            format!("bytes {from}-{}/{len}", to - 1),
        );
    }
    tokio::time::sleep(Duration::from_millis(lab.delay_ms)).await;
    if method == Method::HEAD {
        return resp.body(Body::empty()).unwrap();
    }
    if to - from < 4096 {
        return resp.body(Body::from(lab.data.slice(from..to))).unwrap();
    }
    let live = lab.live.fetch_add(1, Ordering::SeqCst) + 1;
    let guard = Live(Arc::clone(&lab.live));
    if lab.max_conns.is_some_and(|m| live > m) {
        return Response::builder().status(503).body(Body::empty()).unwrap();
    }
    let plan = (lab.plan)(lab.bodies.fetch_add(1, Ordering::SeqCst));
    let start = Instant::now();
    let data = lab.data.clone();
    let served = Arc::clone(&lab.served);
    let stream = futures::stream::unfold((from, guard), move |(pos, guard)| {
        let data = data.clone();
        let served = Arc::clone(&served);
        async move {
            if pos >= to {
                return None;
            }
            let sent = pos - from;
            if plan.stall_after.is_some_and(|s| sent >= s) {
                futures::future::pending::<()>().await;
            }
            if plan.rate > 0 {
                let due = Duration::from_secs_f64(sent as f64 / plan.rate as f64);
                tokio::time::sleep_until((start + due).into()).await;
            }
            let end = (pos + CHUNK).min(to);
            served.fetch_add(end - pos, Ordering::Relaxed);
            Some((Ok::<_, std::io::Error>(data.slice(pos..end)), (end, guard)))
        }
    });
    resp.body(Body::from_stream(stream)).unwrap()
}

async fn start(data: Bytes, s: &Scenario) -> (SocketAddr, Arc<AtomicUsize>) {
    let served = Arc::new(AtomicUsize::new(0));
    let lab = Arc::new(Lab {
        data,
        plan: s.plan,
        max_conns: s.max_conns,
        delay_ms: s.delay_ms,
        bodies: AtomicUsize::new(0),
        served: Arc::clone(&served),
        live: Arc::new(AtomicUsize::new(0)),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/{name}", any(serve)).with_state(lab);
    tokio::spawn(async move { axum::serve(listener, app).await });
    (addr, served)
}

/// Deterministic bytes that do not repeat, so misplaced ones change the hash.
fn generate(len: usize) -> Bytes {
    let mut x = 0x9e37_79b9_7f4a_7c15_u64;
    let mut v = Vec::with_capacity(len + 8);
    while v.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.truncate(len);
    v.into()
}

async fn ndm(url: &str, connections: u32, sha: &str) -> Result<f64, String> {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("ndm.db")).unwrap();
    let cfg = EngineConfig {
        no_proxy: true,
        hash_files: std::env::args().any(|a| a == "--hash"),
        ..EngineConfig::default()
    };
    let engine = Engine::new(cfg, store).unwrap();
    let mut req = JobRequest::http_to_dir(url, dir.path().join("out")).unwrap();
    req.policy.connections = connections;
    let job = engine.submit(&req, false).unwrap();
    let (tx, _rx) = watch::channel(Progress::default());
    let t = Instant::now();
    let run = engine.run_job(job.id, CancellationToken::new(), tx);
    let out = tokio::time::timeout(Duration::from_secs(180), run)
        .await
        .map_err(|_| "over 180 s".to_string())?
        .map_err(|e| e.to_string())?;
    let secs = t.elapsed().as_secs_f64();
    match out {
        JobOutcome::Done(r) => {
            let got = std::fs::read(&r.path).map_err(|e| e.to_string())?;
            if hex::encode(Sha256::digest(&got)) == sha {
                Ok(secs)
            } else {
                Err("WRONG BYTES".into())
            }
        }
        other => Err(format!("{other:?}")),
    }
}

/// Time another download tool; its file is checked like ours.
async fn tool(
    name: &'static str,
    url: String,
    connections: u32,
    sha: String,
) -> Result<f64, String> {
    let run = move || {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = std::process::Command::new(name);
        if name == "curl" {
            cmd.args(["-sf", "--noproxy", "*", "--max-time", "180", "-o"])
                .arg(dir.path().join("out"));
        } else {
            cmd.args([
                "-q",
                "--no-conf",
                "--all-proxy=",
                "--file-allocation=none",
                "-k1M",
            ])
            .args([
                "-s",
                &connections.to_string(),
                "-x",
                &connections.to_string(),
            ])
            .args(["-o", "out", "-d"])
            .arg(dir.path());
        }
        let t = Instant::now();
        let st = cmd.arg(url).status().map_err(|e| e.to_string())?;
        let secs = t.elapsed().as_secs_f64();
        if !st.success() {
            return Err(st.to_string());
        }
        let got = std::fs::read(dir.path().join("out")).map_err(|e| e.to_string())?;
        if hex::encode(Sha256::digest(&got)) == sha {
            Ok(secs)
        } else {
            Err("WRONG BYTES".into())
        }
    };
    tokio::task::spawn_blocking(run).await.unwrap()
}

fn show(results: &[Result<f64, String>]) -> String {
    let mut ok: Vec<f64> = results.iter().filter_map(|r| r.clone().ok()).collect();
    ok.sort_by(f64::total_cmp);
    let failed = results.len() - ok.len();
    let mut s = match ok.get(ok.len() / 2) {
        Some(m) => format!("{m:.2} s ({:.2}-{:.2})", ok[0], ok[ok.len() - 1]),
        None => "failed".into(),
    };
    if let Some(e) = results.iter().find_map(|r| r.as_ref().err()) {
        s.push_str(&format!(" [{failed} failed: {}]", &e[..e.len().min(120)]));
    }
    s
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
    };
    let runs: usize = value("--runs").map_or(3, |v| v.parse().expect("--runs N"));
    let only = value("--only");
    let compare = args.iter().any(|a| a == "--compare");
    println!("| Scenario | | NDM, median of {runs} (min-max) | aria2c | curl |");
    println!("| --- | --- | --- | --- | --- |");
    for s in SCENARIOS {
        if only.map_or(s.name == "long", |o| o != s.name) {
            continue;
        }
        let data = generate(s.size);
        let sha = hex::encode(Sha256::digest(&data));
        let mut a = Vec::new();
        let mut waste = Vec::new();
        let mut others = [("aria2c", Vec::new()), ("curl", Vec::new())];
        for _ in 0..runs {
            // A new server per run: the plans count connections from zero.
            let ext = if args.iter().any(|a| a == "--video") {
                "mkv"
            } else {
                "bin"
            };
            let (addr, served) = start(data.clone(), s).await;
            let url = format!("http://{addr}/file.{ext}");
            a.push(ndm(&url, s.connections, &sha).await);
            waste.push(served.load(Ordering::Relaxed) as f64 / s.size as f64 * 100. - 100.);
            if compare {
                for (name, results) in &mut others {
                    let url = format!("http://{}/file.bin", start(data.clone(), s).await.0);
                    results.push(tool(name, url, s.connections, sha.clone()).await);
                }
            }
        }
        let [x, y] = others.map(|(_, r)| if compare { show(&r) } else { "-".into() });
        println!(
            "| {} | {} MB, {} connections, {} | {}, {:.1}% sent in vain | {x} | {y} |",
            s.name,
            s.size / MB,
            s.connections,
            s.what,
            show(&a),
            waste.iter().sum::<f64>() / waste.len() as f64
        );
    }
}
