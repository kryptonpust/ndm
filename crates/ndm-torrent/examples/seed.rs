//! A throw-away local seeder for manual tests: `cargo run -p ndm-torrent
//! --example seed -- <folder> [upload-bytes-per-sec] [piece-bytes]` (0: no limit).
//! Seeds the folder on 127.0.0.1 only (no DHT, no trackers) and prints the magnet link and the
//! peer address to give to `ndm get ... --peer`.
#![allow(missing_docs)]

use std::time::Duration;

use ndm_torrent::{
    AddRequest, TorrentConfig, TorrentDriver, TorrentSession, TorrentSource, create_torrent_file,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let folder = std::path::PathBuf::from(args.next().ok_or("usage: seed <folder> [bps]")?);
    let bps: Option<u32> = args.next().and_then(|a| a.parse().ok()).filter(|n| *n > 0);
    let piece = args.next().and_then(|a| a.parse().ok()).unwrap_or(16384);
    let folder = std::fs::canonicalize(folder)?;
    let (torrent, hash) = create_torrent_file(&folder, Some(piece)).await?;
    let state = std::env::temp_dir().join(format!("ndm-seed-{hash}"));
    let mut cfg = TorrentConfig::local(&state);
    cfg.limits.up_bps = bps;
    let session = TorrentSession::new(cfg).await?;
    let parent = folder
        .parent()
        .ok_or("the folder has no parent")?
        .to_owned();
    session
        .add(&AddRequest {
            source: TorrentSource::File(torrent.clone()),
            output_dir: parent,
            only_files: None,
            peers: Vec::new(),
            metadata_timeout: Duration::from_secs(10),
            limits: ndm_torrent::Limits::default(),
        })
        .await?;
    let addr = session.listen_addr().ok_or("no listen address")?;
    let file = state.join("seed.torrent");
    std::fs::write(&file, &torrent)?;
    println!("magnet:?xt=urn:btih:{hash}");
    println!("peer {addr}");
    println!("torrent {}", file.display());
    loop {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}
