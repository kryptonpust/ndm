//! Windows: run the NSIS installer that `cargo-packager` built. Not run in tests (no
//! Windows host); `cargo check --target x86_64-pc-windows-gnu -p ndm-install` compiles it.

use std::path::Path;

use crate::InstallError;

/// `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`
#[cfg(windows)]
pub(crate) const DETACHED_FLAGS: u32 = 0x0000_0008 | 0x0000_0200 | 0x0800_0000;

/// Start `installer /P /R` (passive: a progress bar and no questions; `/R`: the
/// installer starts NDM again when it is done, a switch of the NSIS template that
/// `cargo-packager` generates) and return at once; the app must quit so the installer
/// can replace its files.
#[cfg(windows)]
pub(crate) fn start_installer(installer: &Path) -> Result<(), InstallError> {
    use std::os::windows::process::CommandExt as _;
    std::process::Command::new(installer)
        .args(["/P", "/R"])
        .creation_flags(DETACHED_FLAGS)
        .spawn()
        .map(|_| ())
        .map_err(crate::io(format!("starting {}", installer.display())))
}

#[cfg(not(windows))]
pub(crate) fn start_installer(_: &Path) -> Result<(), InstallError> {
    Err(InstallError::Helper(
        "the Windows installer can only run on Windows".into(),
    ))
}
