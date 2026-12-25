//! Measure how long a torrent takes to come back after it left the session,
//! with and without the fast resume. Local swarm on 127.0.0.1 only, generated
//! data, nothing leaves the machine.
//!
//! `cargo run --release -p ndm-torrent --example resume_bench -- <work dir> [size in MiB]`
//!
//! For each of the two modes it downloads the torrent from a local seeder,
//! lets it leave the session, then re-adds it twice: once with the data in
//! the page cache, once after the cache was dropped for the data file
//! (`dd oflag=nocache`, no root needed). Each time it reports the seconds
//! until the torrent is finished again.

use std::io::Write as _;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use ndm_torrent::{
    AddRequest, Limits, Phase, TorrentConfig, TorrentDriver, TorrentSession, TorrentSource,
    create_torrent_file,
};

fn write_data(path: &Path, mib: usize) -> std::io::Result<()> {
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut x = 0x9e37_79b9_7f4a_7c15_u64;
    let mut block = vec![0u8; 1 << 20];
    for _ in 0..mib {
        for chunk in block.chunks_mut(8) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            chunk.copy_from_slice(&x.to_le_bytes()[..chunk.len()]);
        }
        f.write_all(&block)?;
    }
    f.flush()?;
    f.get_ref().sync_all()
}

fn drop_cache(path: &Path) {
    // `count=0` + `oflag=nocache` = posix_fadvise(DONTNEED) over the whole file.
    let _ = Command::new("dd")
        .arg(format!("of={}", path.display()))
        .args(["oflag=nocache", "conv=notrunc,fdatasync", "count=0"])
        .stderr(std::process::Stdio::null())
        .status();
}

async fn until_finished(s: &TorrentSession, hash: &str) -> Duration {
    let start = Instant::now();
    loop {
        let st = s.status(hash).await.expect("status");
        assert_ne!(st.phase, Phase::Error, "{:?}", st.error);
        if st.phase == Phase::Finished {
            return start.elapsed();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let mut args = std::env::args().skip(1);
    let work = std::path::PathBuf::from(args.next().expect("work dir"));
    let mib: usize = args.next().map_or(2048, |s| s.parse().expect("MiB"));
    let _ = std::fs::remove_dir_all(&work);
    let seed_root = work.join("seed");
    std::fs::create_dir_all(&seed_root).expect("mkdir");
    let file = seed_root.join("big.bin");
    let t = Instant::now();
    write_data(&file, mib).expect("write data");
    println!(
        "data: {mib} MiB written in {:.1}s",
        t.elapsed().as_secs_f64()
    );
    let (torrent, hash) = create_torrent_file(&file, Some(1 << 20))
        .await
        .expect("create torrent");

    let seeder = TorrentSession::new(TorrentConfig::local(work.join("s-state")))
        .await
        .expect("seeder");
    let req = |out: &Path, peers: Vec<std::net::SocketAddr>| AddRequest {
        source: TorrentSource::File(torrent.clone()),
        output_dir: out.to_path_buf(),
        only_files: None,
        peers,
        metadata_timeout: Duration::from_secs(30),
        limits: Limits::default(),
    };
    seeder.add(&req(&seed_root, vec![])).await.expect("seed");
    let t = until_finished(&seeder, &hash).await;
    println!(
        "seeder: full check of {mib} MiB (warm) took {:.2}s",
        t.as_secs_f64()
    );
    let addr = seeder.listen_addr().expect("addr");

    for fast in [false, true] {
        let name = if fast { "fast-resume" } else { "full-check" };
        let out = work.join(format!("dl-{name}"));
        let mut cfg = TorrentConfig::local(work.join(format!("l-state-{name}")));
        cfg.fast_resume = fast;
        let leech = TorrentSession::new(cfg).await.expect("leech");
        let r = req(&out, vec![addr]);
        let t = Instant::now();
        leech.add(&r).await.expect("add");
        until_finished(&leech, &hash).await;
        println!("[{name}] download took {:.1}s", t.elapsed().as_secs_f64());
        let data = out.join("big.bin");
        for cache in ["warm", "cold"] {
            leech.remove(&hash, false).await.expect("leave");
            if cache == "cold" {
                drop_cache(&data);
            }
            let t = Instant::now();
            leech.add(&r).await.expect("re-add");
            until_finished(&leech, &hash).await;
            println!(
                "[{name}] resume, {cache} page cache: {:.2}s (fast-resume offers: {})",
                t.elapsed().as_secs_f64(),
                leech.fast_resume_offers()
            );
        }
        leech.shutdown().await;
        let _ = std::fs::remove_dir_all(&out);
    }
    seeder.shutdown().await;
    let _ = std::fs::remove_dir_all(&work);
}
