//! How much several devices together gain, and what they cost the source.
//!
//! ```text
//! cargo run --release -p ndm-swarm --example swarm_bench -- [--runs N] [--mib N] [--only TEXT]
//! ```
//!
//! Real time, real HTTP on the loopback interface, real files, real hashes, the default
//! settings. Simulated are the lines (the server sends to each at a fixed speed) and
//! the connections between devices (in memory, with a speed and a latency). So this
//! measures the decisions, not iroh, not Wi-Fi and not a real internet line.
//!
//! The files go to the temporary directory: on a busy computer set `TMPDIR` to a RAM disk,
//! or its disk is what is measured.
//!
//! `alone` is the time of the best single device: the same code without company. The
//! first row also shows NDM's ordinary engine on the same line. `source` is what the
//! source sent, compared with the size of the file.
#![allow(clippy::print_stdout, clippy::expect_used)]

#[path = "../tests/common/mod.rs"]
mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::server::Server;
use common::{Device, Net, Origin, check_file, key};
use ndm_engine::{Engine, EngineConfig, JobOutcome};
use ndm_store::Store;
use ndm_swarm::*;
use ndm_types::JobRequest;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const MIB: u64 = 1 << 20;
/// Request to first byte.
const SERVER_DELAY: Duration = Duration::from_millis(40);

/// A device: which line it is on, and what it uploads to other devices in MiB/s.
#[derive(Clone, Copy)]
struct Spec {
    line: usize,
    up: u64,
}

struct Scenario {
    name: &'static str,
    /// MiB/s.
    lines: &'static [u64],
    /// The first one gets the file.
    devices: &'static [Spec],
    /// Between devices.
    latency_ms: u64,
}

const fn on(line: usize, up: u64) -> Spec {
    Spec { line, up }
}

const LAN: u64 = 80;

const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "two lines: PC 40, phone 20 (5G), both at home",
        lines: &[40, 20],
        devices: &[on(0, LAN), on(1, LAN)],
        latency_ms: 3,
    },
    Scenario {
        name: "two equal lines of 40",
        lines: &[40, 40],
        devices: &[on(0, LAN), on(1, LAN)],
        latency_ms: 3,
    },
    Scenario {
        name: "three lines: 40, 20, 10",
        lines: &[40, 20, 10],
        devices: &[on(0, LAN), on(1, LAN), on(2, LAN)],
        latency_ms: 3,
    },
    Scenario {
        name: "same line of 40, two devices",
        lines: &[40],
        devices: &[on(0, LAN), on(0, LAN)],
        latency_ms: 3,
    },
    Scenario {
        name: "same line of 40, three devices",
        lines: &[40],
        devices: &[on(0, LAN), on(0, LAN), on(0, LAN)],
        latency_ms: 3,
    },
    Scenario {
        name: "helper elsewhere: PC 40, office 40 but uploads 5",
        lines: &[40, 40],
        devices: &[on(0, LAN), on(1, 5)],
        latency_ms: 40,
    },
    Scenario {
        name: "much slower helper: 40 and 2",
        lines: &[40, 2],
        devices: &[on(0, LAN), on(1, LAN)],
        latency_ms: 3,
    },
];

fn config() -> EngineConfig {
    EngineConfig {
        no_proxy: true,
        ..EngineConfig::default()
    }
}

async fn server(origin: &Origin, s: &Scenario) -> (Arc<Server>, url::Url) {
    let mut server = Server::new(origin.data.clone());
    server.delay = SERVER_DELAY;
    for (i, speed) in s.lines.iter().enumerate() {
        server
            .lines
            .insert(i.to_string(), Throttle::new(speed * MIB));
    }
    server.start().await
}

struct Outcome {
    secs: f64,
    /// Sent by the source, as a share of the file.
    source: f64,
    /// Share of the pieces in the file that each device fetched.
    shares: Vec<f64>,
}

async fn swarm(origin: &Origin, s: &Scenario, devices: &[Spec]) -> Outcome {
    let (server, url) = server(origin, s).await;
    let seed = |line: usize| {
        let headers = [("x-line".to_owned(), line.to_string())];
        HttpSeed::new(&config(), url.clone(), &headers).expect("seed")
    };
    let list: Vec<Device> = devices
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let lane = u8::try_from(d.line).expect("small");
            let mut dev = Device::new(i, origin, lane, &Throttle::unlimited(), i == 0);
            dev.seed = Arc::new(seed(d.line));
            dev.up = Throttle::new(d.up * MIB);
            dev
        })
        .collect();
    let dir = tempfile::tempdir().expect("tmp");
    let started = Instant::now();
    let source = seed(devices[0].line).describe().await.expect("probe");
    let me = key(0);
    let manifest = Manifest::new(
        source.expect("usable"),
        DEFAULT_PIECE_SIZE,
        None,
        vec![me.id()],
        me.id(),
    )
    .and_then(|m| m.sign(&me))
    .expect("manifest");
    let mut net = Net {
        manifest,
        devices: Vec::new(),
        latency: Duration::from_millis(s.latency_ms),
    };
    for d in list {
        net.join(dir.path(), d).await;
    }
    let report = net.devices[0].result().await.expect("download");
    let secs = started.elapsed().as_secs_f64();
    check_file(&net.devices[0], origin);
    // Before the others stop, so that nothing they still fetch is missed.
    for d in &mut net.devices[1..] {
        d.result().await.expect("helper");
    }
    let size = origin.data.len() as f64;
    let by = report.by_device();
    Outcome {
        secs,
        source: server.sent.load(Ordering::Relaxed) as f64 / size,
        shares: (0..devices.len())
            .map(|i| by.get(&key(i).id()).map_or(0, Vec::len) as f64 / report.origins.len() as f64)
            .collect(),
    }
}

/// The ordinary engine on the first line.
async fn engine(origin: &Origin, s: &Scenario) -> f64 {
    let (_server, url) = server(origin, s).await;
    let dir = tempfile::tempdir().expect("tmp");
    let store = Store::open(&dir.path().join("ndm.db")).expect("store");
    let engine = Engine::new(config(), store).expect("engine");
    let mut req = JobRequest::http_to_dir(url.as_str(), dir.path().join("out")).expect("request");
    req.headers = vec![("x-line".into(), "0".into())];
    let started = Instant::now();
    let job = engine.submit(&req, false).expect("submit");
    let (tx, _rx) = watch::channel(ndm_engine::Progress::default());
    let out = engine.run_job(job.id, CancellationToken::new(), tx).await;
    assert!(matches!(out, Ok(JobOutcome::Done(_))), "engine failed");
    started.elapsed().as_secs_f64()
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn arg(name: &str) -> Option<String> {
    let mut args = std::env::args();
    args.find(|a| a == name)?;
    args.next()
}

#[tokio::main]
async fn main() {
    let number = |name, default| arg(name).map_or(default, |v| v.parse().expect("a number"));
    let runs = number("--runs", 3).max(1);
    let mib = number("--mib", 512);
    let only = arg("--only").unwrap_or_default();
    let origin = Origin::new(mib * MIB);
    println!("{mib} MiB, median (fastest to slowest) of {runs}, speeds in MiB/s\n");
    println!("| Devices | Alone | Together | Gain | Sum of lines allows | Source sent | Shares |");
    println!("| --- | --- | --- | --- | --- | --- | --- |");
    for (i, s) in SCENARIOS.iter().enumerate() {
        if !s.name.contains(&only) {
            continue;
        }
        // The first device is on the fastest line in every scenario.
        let (mut alone, mut both, mut sent) = (vec![], vec![], vec![]);
        let mut shares = Vec::new();
        for _ in 0..runs {
            alone.push(swarm(&origin, s, &s.devices[..1]).await.secs);
            let o = swarm(&origin, s, s.devices).await;
            both.push(o.secs);
            sent.push(o.source);
            shares = o.shares;
        }
        let (a, b) = (median(&mut alone), median(&mut both));
        let ideal = s.lines.iter().sum::<u64>() as f64 / s.lines[0] as f64;
        let shares: Vec<_> = shares
            .iter()
            .map(|s| format!("{:.0}%", s * 100.0))
            .collect();
        println!(
            "| {} | {a:.1} s ({:.1}-{:.1}) | {b:.1} s ({:.1}-{:.1}) | {:.2}x | {ideal:.2}x | {:.0}% (max {:.0}%) | {} |",
            s.name,
            alone[0],
            alone[alone.len() - 1],
            both[0],
            both[both.len() - 1],
            a / b,
            median(&mut sent) * 100.0,
            sent[sent.len() - 1] * 100.0,
            shares.join(", "),
        );
        if i == 0 {
            let mut t = Vec::new();
            for _ in 0..runs {
                t.push(engine(&origin, s).await);
            }
            println!(
                "| (ordinary engine, PC alone) | {:.1} s | | | | | |",
                median(&mut t)
            );
        }
    }
}
