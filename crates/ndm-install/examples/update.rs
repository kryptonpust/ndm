//! Puts a new version in place exactly as the running app does after it has checked the download,
//! and starts it again. For the tests on real computers (`scripts/release/try-mac.sh`).
//! Usage: `update FILE [APP]`: a `.dmg` and the `.app` to replace, or the Windows installer.

use std::path::PathBuf;

use ndm_install::{InstallKind, Installed, install};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1).map(PathBuf::from);
    let file = args.next().ok_or("which file?")?;
    let kind = match args.next() {
        Some(app) => InstallKind::MacBundle { app },
        None => InstallKind::Windows,
    };
    if let Installed::Relaunch(new) = install(&kind, &file, Vec::new())? {
        new.spawn_delayed(2)?;
    }
    Ok(())
}
