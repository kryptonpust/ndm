//! What `--all-devices` gains over the ordinary engine, with everything real but the lines.
//!
//! ```text
//! TMPDIR=/dev/shm cargo run --release -p ndm-together --example together_bench -- [--runs N] [--only TEXT]
//! ```
//!
//! Engines, databases, encrypted mesh connections (loopback) and the timings of the product.
//! The source is a local HTTP server that sends to each device at a fixed speed. "Alone" is
//! the ordinary engine on the same line, which is what people have without other devices.
#![allow(clippy::print_stdout, clippy::expect_used)]

#[path = "../tests/common/mod.rs"]
mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::server::Server;
use common::*;
use ndm_swarm::Throttle;
use ndm_together::Config;

struct Scenario {
    name: &'static str,
    /// MiB, and MiB/s per device; the first one wants the file.
    mib: usize,
    lines: &'static [usize],
    /// All of them share the first line, and nothing tells beforehand.
    shared: bool,
    /// MiB/s per connection, 0: any.
    each: usize,
}

const fn lines(name: &'static str, mib: usize, lines: &'static [usize]) -> Scenario {
    Scenario {
        name,
        mib,
        lines,
        shared: false,
        each: 0,
    }
}

const SCENARIOS: &[Scenario] = &[
    lines("two lines, 20 and 20", 512, &[20, 20]),
    lines("two lines, 20 and 10", 512, &[20, 10]),
    lines("three lines, 20 each", 512, &[20, 20, 20]),
    lines("two lines, 20 and 1", 512, &[20, 1]),
    Scenario {
        name: "one line of 20, not known beforehand",
        mib: 512,
        lines: &[20, 20],
        shared: true,
        each: 0,
    },
    Scenario {
        name: "two lines of 40, the server gives each connection 2",
        mib: 512,
        lines: &[40, 40],
        shared: false,
        each: 2,
    },
    lines("a file of 64 MiB, two lines of 20", 64, &[20, 20]),
];

/// The timings of the product; only the addresses of the test server are let through.
fn real(dir: &Path) -> Config {
    Config {
        allow_loopback: true,
        ..Config::new(dir.join("help"))
    }
}

async fn serve(s: &Scenario, names: &[&str], all: &bytes::Bytes) -> (Arc<Server>, url::Url) {
    // Servers run until the end: they must share the one copy of the data.
    let mut server = Server::new(all.slice(..s.mib * MIB));
    server.delay = Duration::from_millis(40);
    server.each = (s.each * MIB) as u64;
    let first = Throttle::new((s.lines[0] * MIB) as u64);
    for (name, speed) in names.iter().zip(s.lines) {
        let line = if s.shared {
            first.clone()
        } else {
            Throttle::new((speed * MIB) as u64)
        };
        server.lines.insert((*name).into(), line);
    }
    server.start().await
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
    let runs: usize = arg("--runs").map_or(3, |v| v.parse().expect("a number"));
    let only = arg("--only").unwrap_or_default();
    let names = ["pc", "phone", "laptop"];
    let largest = SCENARIOS.iter().map(|s| s.mib).max();
    let all = data(largest.unwrap_or(0) * MIB);
    println!("median (fastest to slowest) of {runs}, speeds in MiB/s\n");
    println!("| Situation | Alone | With all devices | Gain | Sent by the source | Said |");
    println!("| --- | --- | --- | --- | --- | --- |");
    for s in SCENARIOS.iter().filter(|s| s.name.contains(&only)) {
        let nodes = {
            let mut v = Vec::new();
            for n in &names[..s.lines.len()] {
                v.push(Node::with(n, real).await);
            }
            v
        };
        for n in &nodes[1..] {
            nodes[0].pair(n).await;
        }
        for n in &nodes {
            n.on_line(n.name).await;
        }
        let (mut alone, mut together, mut sent) = (vec![], vec![], vec![]);
        let mut said = String::new();
        for _ in 0..runs {
            for with in [false, true] {
                let (server, url) = serve(s, &names, &all).await;
                let mut req = nodes[0].request(&url);
                if !with {
                    req.policy.together = None;
                }
                let began = Instant::now();
                let job = nodes[0].start(&req);
                let id = job.id;
                let r = job.done(&server).await;
                let took = began.elapsed().as_secs_f64();
                std::fs::remove_file(r.path).expect("remove");
                if with {
                    together.push(took);
                    sent.push(total(&server));
                    let info = nodes[0].info(id);
                    let all = server.data.len() as f64;
                    let share = |d: &ndm_types::DeviceShare| {
                        format!("{} {:.0}%", d.name, d.bytes as f64 / all * 100.0)
                    };
                    let shares: Vec<_> = info.devices.iter().map(share).collect();
                    said = info.note.unwrap_or_else(|| shares.join(", "));
                } else {
                    alone.push(took);
                }
            }
        }
        let (a, b) = (median(&mut alone), median(&mut together));
        println!(
            "| {} | {a:.1} s ({:.1}-{:.1}) | {b:.1} s ({:.1}-{:.1}) | {:.2}x | {:.0}% | {said} |",
            s.name,
            alone[0],
            alone[runs - 1],
            together[0],
            together[runs - 1],
            a / b,
            median(&mut sent) * 100.0,
        );
        for n in &nodes {
            n.is_clean().await;
            n.stop().await;
        }
    }
}
