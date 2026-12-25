//! Does a second device of the same person make a torrent faster, and how much is then
//! fetched twice? Everything on 127.0.0.1. Each device has a seeder of its own with a limited
//! upload, which stands for its internet line. The devices reach each other through a small
//! forwarder, which stands for the mesh channel.
//!
//!   cargo run --release -p ndm-torrent --example together_proof

use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use ndm_torrent::{
    AddRequest, Limits, Phase, TorrentConfig, TorrentDriver, TorrentSession, TorrentSource,
    create_torrent_file,
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const SIZE: usize = 192 << 20;
const LINE: u32 = 5 << 20;

type R<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, PartialEq, Debug)]
enum How {
    Alone,
    /// The helper starts at the same time and reads from the middle on.
    Steered,
    /// As `Steered`, but the helper comes when the first device has a piece. Two librqbit
    /// peers that both start empty never tell each other what they get: no bitfield is
    /// sent, and without one `should_transmit_have` takes the other to have everything.
    Joined,
    /// As `Joined`, without the reader.
    JoinedFree,
}

async fn session(dir: &Path, name: &str, up: Option<u32>) -> R<TorrentSession> {
    let mut c = TorrentConfig::local(dir.join(format!("{name}-state")));
    c.limits.up_bps = up;
    Ok(TorrentSession::new(c).await?)
}

fn request(torrent: &[u8], dir: std::path::PathBuf, peers: Vec<SocketAddr>) -> AddRequest {
    AddRequest {
        source: TorrentSource::File(torrent.to_vec()),
        output_dir: dir,
        only_files: None,
        peers,
        metadata_timeout: Duration::from_secs(5),
        limits: Limits::default(),
    }
}

/// A port on 127.0.0.1 that leads to `to`.
async fn forward(to: SocketAddr) -> R<SocketAddr> {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let at = l.local_addr()?;
    tokio::spawn(async move {
        while let Ok((mut a, _)) = l.accept().await {
            tokio::spawn(async move {
                if let Ok(mut b) = tokio::net::TcpStream::connect(to).await {
                    let _ = tokio::io::copy_bidirectional(&mut a, &mut b).await;
                }
            });
        }
    });
    Ok(at)
}

async fn run(how: How, torrent: &[u8], hash: &str, seed_dir: &Path) -> R<()> {
    let tmp = tempfile::tempdir()?;
    let d = tmp.path();
    let mut seeds = Vec::new();
    for i in 0..2 {
        let s = session(d, &format!("seed{i}"), Some(LINE)).await?;
        s.add(&request(torrent, seed_dir.to_path_buf(), Vec::new()))
            .await?;
        while s.status(hash).await?.phase != Phase::Finished {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        seeds.push(s);
    }
    let at = |i: usize| seeds[i].listen_addr().ok_or("no address");
    let (a, b) = (session(d, "a", None).await?, session(d, "b", None).await?);
    let begun = Instant::now();
    a.add(&request(torrent, d.join("a"), vec![at(0)?])).await?;
    if how != How::Alone {
        if matches!(how, How::Joined | How::JoinedFree) {
            while a.status(hash).await?.done == 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        let to_a = forward(a.listen_addr().ok_or("no address")?).await?;
        b.add(&request(torrent, d.join("b"), vec![at(1)?, to_a]))
            .await?;
        if how != How::JoinedFree {
            let mut r = b.read_file(hash, 0).await?;
            tokio::spawn(async move {
                let _ = r.seek(std::io::SeekFrom::Start(SIZE as u64 / 2)).await;
                let mut buf = vec![0; 1 << 18];
                while matches!(r.read(&mut buf).await, Ok(n) if n > 0) {}
            });
        }
    }
    while a.status(hash).await?.phase != Phase::Finished {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let took = begun.elapsed().as_secs_f64();
    let sent = [
        seeds[0].status(hash).await?.live.uploaded,
        seeds[1].status(hash).await?.live.uploaded,
    ];
    let mb = |n: u64| n as f64 / f64::from(1 << 20);
    println!(
        "{how:?}: {took:.1} s; from outside {:.0} + {:.0} MB, {:.0}% more than the file",
        mb(sent[0]),
        mb(sent[1]),
        ((sent[0] + sent[1]) as f64 / SIZE as f64 - 1.0) * 100.0
    );
    for s in seeds.iter().chain([&a, &b]) {
        s.shutdown().await;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> R<()> {
    let tmp = tempfile::tempdir()?;
    let seed_dir = tmp.path().join("seed");
    std::fs::create_dir_all(&seed_dir)?;
    let mut x = 0x9e37_79b9_u32;
    let data: Vec<u8> = (0..SIZE)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 11) as u8
        })
        .collect();
    let file = seed_dir.join("file.bin");
    std::fs::write(&file, data)?;
    let (torrent, hash) = create_torrent_file(&file, Some(1 << 18)).await?;
    // Each on its own "lines", so they can run side by side.
    let one = |how| run(how, &torrent, &hash, &seed_dir);
    tokio::try_join!(
        one(How::Alone),
        one(How::Steered),
        one(How::Joined),
        one(How::JoinedFree)
    )?;
    Ok(())
}
