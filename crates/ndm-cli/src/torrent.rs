//! The BitTorrent side of the CLI: magnet links, `.torrent` files, `--select`
//! and `ndm files`.

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use ndm_client::{Client, JobView};
use ndm_types::Source;
use ndm_types::torrent::{TorrentInfo, parse_selection};

use crate::progress::human_bytes;

/// The torrent source `target` names, or `None` when it is not a torrent
/// (then it is an `http(s)` URL). A target is a torrent if it is a `magnet:`
/// link or a path ending in `.torrent`.
pub fn source(target: &str, select: Option<&str>, peers: &[String]) -> Result<Option<Source>> {
    let is_file = target.to_ascii_lowercase().ends_with(".torrent");
    if !target.starts_with("magnet:") && !is_file {
        if select.is_some() || !peers.is_empty() {
            bail!("--select and --peer only apply to magnet links and .torrent files");
        }
        return Ok(None);
    }
    let mut src = if is_file {
        let bytes = std::fs::read(target).with_context(|| format!("reading {target}"))?;
        Source::torrent_file(&bytes)?
    } else {
        Source::magnet(target)?
    };
    if let Source::Torrent {
        select: sel,
        peers: p,
        ..
    } = &mut src
    {
        if let Some(s) = select {
            *sel = Some(parse_selection(s)?);
        }
        p.extend(peers.iter().cloned());
    }
    Ok(Some(src))
}

/// The daemon's torrent mode for `--torrent-net`.
pub fn net(name: &str) -> ndm_daemon::TorrentNet {
    match name {
        "local" => ndm_daemon::TorrentNet::Local,
        "off" => ndm_daemon::TorrentNet::Off,
        _ => ndm_daemon::TorrentNet::Internet,
    }
}

/// Give an embedded engine (`--no-daemon`) a BitTorrent session, started on first use.
pub fn install(engine: &ndm_engine::Engine, net_name: &str, paths: &ndm_proto::Paths) {
    use ndm_torrent::{LazySession, TorrentConfig};
    let dir = paths
        .db
        .parent()
        .map_or_else(|| paths.cache_dir.clone(), |d| d.join("torrent"));
    let cfg = match net_name {
        "off" => return,
        "local" => TorrentConfig::local(dir),
        _ => TorrentConfig::new(dir),
    };
    engine.set_torrent_provider(std::sync::Arc::new(LazySession::new(cfg)));
}

/// A speed for `--down` / `--up` (see [`ndm_types::torrent::parse_rate`]).
fn parse_rate(s: &str) -> Result<Option<u64>> {
    Ok(ndm_types::torrent::parse_rate(s)?)
}

fn show_rate(r: Option<u64>) -> String {
    r.map_or_else(
        || "no limit".to_owned(),
        |b| format!("{}/s", human_bytes(b)),
    )
}

/// `ndm limit <id> [--down RATE] [--up RATE]`: set, or show, the job's speed limits.
pub async fn limit(
    client: &Client,
    id: &str,
    down: Option<&str>,
    up: Option<&str>,
) -> Result<ExitCode> {
    let mut job = client.find_job(id).await?;
    let policy = &job.request.policy;
    let (mut d, mut u) = (policy.max_bytes_per_sec, policy.max_up_bytes_per_sec);
    if down.is_some() || up.is_some() {
        if let Some(s) = down {
            d = parse_rate(s)?;
        }
        if let Some(s) = up {
            u = parse_rate(s)?;
        }
        job = client.set_limits(job.id, d, u).await?;
    }
    println!(
        "{}  download {}, upload {}",
        &job.id.to_string()[..8],
        show_rate(job.request.policy.max_bytes_per_sec),
        show_rate(job.request.policy.max_up_bytes_per_sec)
    );
    Ok(ExitCode::SUCCESS)
}

/// `ndm files <id> [--select 1,3 | --all] [--first 3]`: the files of a torrent job,
/// optionally changing the selection and what comes first.
pub async fn files(
    client: &Client,
    id: &str,
    select: Option<&str>,
    all: bool,
    first: Option<&str>,
) -> Result<ExitCode> {
    let mut job = client.find_job(id).await?;
    if select.is_some() || all || first.is_some() {
        let info = job.torrent.as_ref().context("this job has no file list")?;
        let first = match first.map(str::trim) {
            Some("") => Some(Vec::new()),
            Some(f) => Some(parse_selection(f)?),
            None => None,
        };
        let mut files = match select {
            Some(s) => parse_selection(s)?,
            None if all => info.files.iter().map(|f| f.index).collect(),
            None => info.selected_indices(),
        };
        // Asking for a file first is asking for it.
        files.extend(first.iter().flatten());
        files.sort_unstable();
        files.dedup();
        job = client
            .select_files(job.id, &files, first.as_deref())
            .await?;
    }
    print_files(&job)?;
    Ok(ExitCode::SUCCESS)
}

fn print_files(job: &JobView) -> Result<()> {
    let Some(info) = &job.torrent else {
        bail!(
            "job {} has no file list (it is not a torrent, or the torrent has not started yet)",
            job.id
        );
    };
    let done = job
        .progress
        .torrent
        .as_ref()
        .map(|t| t.file_done.clone())
        .unwrap_or_default();
    print_info(info, &done);
    Ok(())
}

/// A table of the files: index, selected, size, progress, path.
pub fn print_info(info: &TorrentInfo, file_done: &[u64]) {
    println!(
        "{}  ({} files, {})",
        info.name,
        info.files.len(),
        human_bytes(info.total_size)
    );
    println!(
        "{:>4}  {:<3}  {:>10}  {:>5}  PATH",
        "#", "SEL", "SIZE", "DONE"
    );
    for f in &info.files {
        let done = file_done.get(f.index as usize).copied().unwrap_or(0);
        let pct = (done * 100).checked_div(f.size).unwrap_or(100);
        println!(
            "{:>4}  {:<3}  {:>10}  {:>4}%  {}",
            f.index,
            match (f.selected, f.first) {
                (true, true) => "1st",
                (true, false) => "yes",
                _ => "no",
            },
            human_bytes(f.size),
            pct,
            f.path
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_not_torrents() {
        assert!(
            source("https://example.com/a.bin", None, &[])
                .expect("ok")
                .is_none()
        );
        assert!(source("https://example.com/a.bin", Some("1"), &[]).is_err());
    }

    #[test]
    fn magnet_with_selection_and_peers() {
        let s = source(
            "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&dn=x",
            Some("1,3"),
            &["127.0.0.1:6881".into()],
        )
        .expect("ok")
        .expect("torrent");
        match s {
            Source::Torrent {
                info_hash,
                select,
                peers,
                ..
            } => {
                assert_eq!(info_hash, "c12fe1c06bba254a9dc9f519b335aa7c1367a88a");
                assert_eq!(select, Some(vec![1, 3]));
                assert_eq!(peers, vec!["127.0.0.1:6881".to_string()]);
            }
            Source::Http { .. } | Source::Hls { .. } => panic!("expected a torrent"),
        }
        assert!(
            source(
                "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a",
                Some("x"),
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn a_missing_torrent_file_is_an_error_not_a_url() {
        assert!(source("/definitely/not/here.torrent", None, &[]).is_err());
    }
}
