//! The small job rows the popup shows. Slim on purpose: the browser accepts at
//! most 1 MB per message, and a `JobView` carries paths, hashes and every part.

use ndm_client::{JobView, PartView};
use ndm_types::JobState;
use serde_json::{Value, json};

/// Cells in the segmented bar.
pub const BAR_CELLS: usize = 32;

/// Host (and port) of the link, without path or query: signed links keep their
/// secrets there, and the popup only needs to say where a file comes from.
fn source_url(job: &JobView) -> Option<url::Url> {
    // Through JSON so that new kinds of source never break this code.
    let v = serde_json::to_value(&job.request.source).ok()?;
    url::Url::parse(v.get("url")?.as_str()?).ok()
}

fn name_of(job: &JobView) -> String {
    if !job.progress.filename.is_empty() {
        return job.progress.filename.clone();
    }
    if let Some(r) = &job.resolved
        && !r.filename.is_empty()
    {
        return r.filename.clone();
    }
    let url = source_url(job);
    let last = url
        .as_ref()
        .and_then(|u| u.path_segments()?.next_back().map(str::to_owned))
        .filter(|s| !s.is_empty());
    match last {
        Some(s) => percent_decode(&s),
        None => url
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default(),
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(h) = s.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(h, 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Fill `cells` (0..=100 percent done) and return the cells with a connection
/// working on them.
pub fn bar(parts: &[PartView], total: u64) -> (Vec<u8>, Vec<u8>) {
    let mut cells = vec![0u8; BAR_CELLS];
    let mut live = Vec::new();
    if total == 0 {
        return (cells, live);
    }
    for (i, cell) in cells.iter_mut().enumerate() {
        let lo = total * i as u64 / BAR_CELLS as u64;
        let hi = total * (i as u64 + 1) / BAR_CELLS as u64;
        let span = (hi - lo).max(1);
        let mut done = 0u64;
        let mut active = false;
        for p in parts {
            let (s, e) = (p.start.max(lo), p.end.min(hi));
            if s >= e {
                continue;
            }
            let filled_to = (p.start + p.done).min(e);
            done += filled_to.saturating_sub(s);
            active |= p.active;
        }
        *cell = u8::try_from((done * 100 / span).min(100)).unwrap_or(100);
        if active && *cell < 100 {
            live.push(i as u8);
        }
    }
    (cells, live)
}

/// One row for the popup.
pub fn row(job: &JobView) -> Value {
    let total = job
        .progress
        .total
        .or_else(|| job.resolved.as_ref().and_then(|r| r.size));
    let done = match &job.state {
        JobState::Done => job
            .receipt
            .as_ref()
            .map_or(job.progress.bytes_done, |r| r.size),
        _ => job.progress.bytes_done,
    };
    let (state, detail, fail_class) = match &job.state {
        JobState::Queued => ("queued", None, None),
        JobState::Resolving => ("resolving", None, None),
        JobState::Transferring => ("downloading", None, None),
        JobState::Verifying => ("verifying", None, None),
        JobState::Materialising => ("finishing", None, None),
        JobState::Done => ("done", None, None),
        JobState::Paused => ("paused", None, None),
        JobState::Waiting(why) => ("waiting", Some(why.clone()), None),
        JobState::Failed(e) => (
            "failed",
            Some(e.message.clone()),
            serde_json::to_value(e.class)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned)),
        ),
        JobState::Cancelled => ("cancelled", None, None),
    };
    let (cells, live) = match (&job.state, total) {
        (JobState::Done, _) => (vec![100u8; BAR_CELLS], Vec::new()),
        (_, Some(t)) => bar(&job.progress.parts, t),
        _ => (vec![0u8; BAR_CELLS], Vec::new()),
    };
    let host = source_url(job).and_then(|u| {
        u.host_str().map(|h| match u.port() {
            Some(p) => format!("{h}:{p}"),
            None => h.to_owned(),
        })
    });
    json!({
        "id": job.id.to_string(),
        "name": name_of(job),
        "host": host,
        "state": state,
        "detail": detail,
        "fail_class": fail_class,
        "bytes_done": done,
        "total": total,
        "speed_bps": job.progress.speed_bps,
        "bar": cells,
        "live": live,
        "created_at_ms": job.created_at_ms,
        "updated_at_ms": job.updated_at_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(start: u64, end: u64, done: u64, active: bool) -> PartView {
        PartView {
            start,
            end,
            done,
            active,
        }
    }

    #[test]
    fn bar_shows_done_and_live_cells() {
        // 3200 bytes: cells of 100 bytes. Part one is done, part two half done.
        let parts = [part(0, 1600, 1600, false), part(1600, 3200, 800, true)];
        let (cells, live) = bar(&parts, 3200);
        assert_eq!(cells.len(), BAR_CELLS);
        assert!(cells[..16].iter().all(|&c| c == 100));
        assert!(cells[16..24].iter().all(|&c| c == 100));
        assert!(cells[24..].iter().all(|&c| c == 0));
        assert_eq!(live, (24..32).collect::<Vec<u8>>());
    }

    #[test]
    fn bar_without_a_size_is_empty() {
        assert_eq!(bar(&[], 0).0, vec![0u8; BAR_CELLS]);
    }

    #[test]
    fn names_fall_back_to_the_link() {
        assert_eq!(percent_decode("a%20b%zz"), "a b%zz");
    }
}
