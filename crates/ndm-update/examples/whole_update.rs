//! A whole update on a real computer, as the app does it: a feed is read over https, verified,
//! the file downloaded, verified and put in place, and the new version started. The key is made
//! here and thrown away, and the feed is only on this computer: nothing real is involved.
//! For the tests (`scripts/release/try-mac.sh`, `try-windows.ps1`).
//!
//! Usage: `whole_update FOLDER FILE [APP]`. `scripts/release/update-place.sh FOLDER` serves the
//! folder; FILE is a `.dmg` (APP is the `.app` to replace) or the Windows installer.

use std::path::PathBuf;

use ndm_publisher::SigningKeys;
use ndm_update::{
    Artifact, CheckResult, Config, FeedBody, InstallKind, Installed, SCHEMA_FEED, Updater, Version,
    now, sign_feed,
};
use sha2::Digest as _;

const PLACE: &str = "https://localhost:8443";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1).map(PathBuf::from);
    let folder = args.next().ok_or("which folder?")?;
    let file = args.next().ok_or("which file?")?;
    let kind = match args.next() {
        Some(app) => InstallKind::MacBundle { app },
        None => InstallKind::Windows,
    };

    let key = SigningKeys::generate()?;
    let bytes = std::fs::read(&file)?;
    std::fs::write(folder.join("new"), &bytes)?;
    let feed = FeedBody {
        schema: SCHEMA_FEED.into(),
        channel: "stable".into(),
        version: "9.9.9".into(),
        released_at: now(),
        expires_at: now() + 3600,
        min_daemon_api: 1,
        artifacts: vec![Artifact {
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            format: kind.artifact_format().ok_or("no format")?.into(),
            url: format!("{PLACE}/new"),
            size: bytes.len() as u64,
            sha256: hex::encode(sha2::Sha256::digest(&bytes)),
            blake3: blake3::hash(&bytes).to_hex().to_string(),
        }],
        notes_url: format!("{PLACE}/notes"),
    };
    std::fs::write(folder.join("stable.json"), sign_feed(&feed, &key)?)?;

    let work = tempfile::tempdir()?.keep();
    let updater = Updater::new(Config {
        keys: vec![key.public()?],
        feed_base: PLACE.parse()?,
        current: Version::parse(env!("CARGO_PKG_VERSION"))?,
        work_dir: work.join("updates"),
        prefs_path: work.join("update.json"),
        kind,
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
    })?;
    let CheckResult::Available(release) = updater.check().await? else {
        return Err("no update found".into());
    };
    println!("found {}", release.version);
    let got = updater.download(&release, |_, _| {}).await?;
    println!("downloaded and verified {}", got.display());
    let installed = updater.install(&release, &got, Vec::new()).await?;
    // As the app does: on Windows the installer that runs keeps its file.
    let _ = std::fs::remove_file(&got);
    if let Installed::Relaunch(new) = installed {
        new.spawn_delayed(2)?;
    }
    println!("installed");
    Ok(())
}
