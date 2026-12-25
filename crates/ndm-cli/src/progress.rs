//! A single-line progress display on stderr.

use std::io::Write;
use std::time::{Duration, Instant};

use ndm_engine::Progress;
use tokio::sync::watch;

/// Format a byte count with binary units.
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// What a progress line shows (engine progress or a daemon `ProgressView`).
pub struct Line<'a> {
    pub filename: &'a str,
    pub bytes_done: u64,
    pub total: Option<u64>,
    pub phase: &'a str,
}

impl<'a> From<&'a Progress> for Line<'a> {
    fn from(p: &'a Progress) -> Self {
        Self {
            filename: &p.filename,
            bytes_done: p.bytes_done,
            total: p.total,
            phase: p.phase,
        }
    }
}

/// Render one progress line (no trailing newline).
pub fn render(p: &Line<'_>, speed_bps: f64) -> String {
    let name = if p.filename.is_empty() {
        "…"
    } else {
        p.filename
    };
    let name: String = if name.chars().count() > 32 {
        let tail: String = name
            .chars()
            .rev()
            .take(31)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("…{tail}")
    } else {
        name.to_string()
    };
    match p.total {
        Some(total) if total > 0 => {
            let pct = p.bytes_done as f64 * 100.0 / total as f64;
            let eta = if speed_bps > 1.0 {
                let secs = (total.saturating_sub(p.bytes_done)) as f64 / speed_bps;
                format!(" eta {}s", secs.ceil() as u64)
            } else {
                String::new()
            };
            format!(
                "{name}  {pct:5.1}%  {} / {}  {}/s{eta}  [{}]",
                human_bytes(p.bytes_done),
                human_bytes(total),
                human_bytes(speed_bps as u64),
                p.phase
            )
        }
        _ => format!(
            "{name}  {}  {}/s  [{}]",
            human_bytes(p.bytes_done),
            human_bytes(speed_bps as u64),
            p.phase
        ),
    }
}

/// Redraw the progress line a few times per second until aborted.
pub async fn print_loop(mut rx: watch::Receiver<Progress>) {
    let mut last = (Instant::now(), 0u64);
    let mut speed = 0.0;
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let p = rx.borrow_and_update().clone();
        let now = Instant::now();
        let dt = now.duration_since(last.0).as_secs_f64();
        if dt > 0.0 {
            let inst = p.bytes_done.saturating_sub(last.1) as f64 / dt;
            speed = if speed == 0.0 {
                inst
            } else {
                speed * 0.7 + inst * 0.3
            };
            last = (now, p.bytes_done);
        }
        eprint!("\r\x1b[2K{}", render(&Line::from(&p), speed));
        let _ = std::io::stderr().flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1536), "1.5 KiB");
        assert_eq!(human_bytes(5 * 1024 * 1024 * 1024), "5.0 GiB");
    }

    #[test]
    fn renders_known_and_unknown_totals() {
        let p = Progress {
            bytes_done: 512,
            total: Some(1024),
            filename: "f.bin".into(),
            phase: "transferring",
            ..Progress::default()
        };
        let line = render(&Line::from(&p), 256.0);
        assert!(line.contains("50.0%") && line.contains("eta 2s"), "{line}");
        let unknown = Progress { total: None, ..p };
        assert!(render(&Line::from(&unknown), 0.0).contains("512 B"));
    }
}
