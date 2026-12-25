//! Putting a downloaded, already verified update in place (architecture §5.1).
//!
//! This crate trusts its input: `ndm-update` checks the signed feed, the size and both
//! hashes before anything here runs. It has no C dependencies, so the Windows and macOS
//! branches compile in a cross-check from Linux.
//!
//! | Install kind | What an update does |
//! |---|---|
//! | AppImage | replace the `.AppImage` file atomically, relaunch it |
//! | Windows installer | run the NSIS installer (`/P /R`: passive, relaunch the app) |
//! | macOS bundle | mount the DMG, swap `NDM.app`, relaunch it |
//! | `.deb`, Flatpak | nothing: the package manager / Flathub updates it |
//! | portable / source build | nothing: the person is pointed at the download page |

mod appimage;
mod kind;
mod macos;
pub mod start;
mod windows;

pub use appimage::replace_appimage;
pub use kind::InstallKind;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Why an install step failed. The text is meant for the person.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// A file operation failed.
    #[error("{what}: {source}")]
    Io {
        /// What was being done.
        what: String,
        /// The error.
        #[source]
        source: std::io::Error,
    },
    /// This install kind does not update itself.
    #[error("this copy of NDM is updated by {0}, not by NDM itself")]
    NotSelfUpdating(&'static str),
    /// A helper program (installer, `hdiutil`) failed.
    #[error("{0}")]
    Helper(String),
}

#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
pub(crate) fn io(what: impl Into<String>) -> impl FnOnce(std::io::Error) -> InstallError {
    let what = what.into();
    move |source| InstallError::Io { what, source }
}

/// How to start the app again after it was replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relaunch {
    /// The program to start.
    pub program: PathBuf,
    /// Its arguments.
    pub args: Vec<OsString>,
}

impl Relaunch {
    /// Start it detached (own process group, no terminal), so it outlives this process.
    pub fn spawn(&self) -> std::io::Result<()> {
        let mut cmd = std::process::Command::new(&self.program);
        cmd.args(&self.args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            // Left over from the AppImage that is being replaced; the new one sets its own.
            .env_remove("APPDIR")
            .env_remove("ARGV0")
            .env_remove("OWD");
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            cmd.creation_flags(windows::DETACHED_FLAGS);
        }
        cmd.spawn().map(|_| ())
    }

    /// Like [`Relaunch::spawn`], but the program starts `secs` seconds later (Unix:
    /// through `sh`), so the caller can quit first: the app allows one instance, and a
    /// copy started while the old one is still running would exit at once.
    pub fn spawn_delayed(&self, secs: u32) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.arg("-c")
                .arg(format!("sleep {secs}; exec \"$0\" \"$@\""))
                .arg(&self.program)
                .args(&self.args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .env_remove("APPDIR")
                .env_remove("ARGV0")
                .env_remove("OWD")
                .process_group(0);
            cmd.spawn().map(|_| ())
        }
        #[cfg(not(unix))]
        {
            let _ = secs;
            self.spawn()
        }
    }
}

/// What happened, and what the caller has to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    /// Files are in place: stop the daemon, start this, and quit.
    Relaunch(Relaunch),
    /// The installer is running and will start the app itself: quit now.
    InstallerStarted,
}

/// Put `artifact` (a file of the format [`InstallKind::artifact_format`] names, already
/// verified) in place. `args` are the arguments the running app was started with; the
/// relaunched app gets them again.
pub fn install(
    kind: &InstallKind,
    artifact: &Path,
    args: Vec<OsString>,
) -> Result<Installed, InstallError> {
    match kind {
        InstallKind::AppImage { path } => {
            replace_appimage(artifact, path)?;
            Ok(Installed::Relaunch(Relaunch {
                program: path.clone(),
                args,
            }))
        }
        InstallKind::Windows => {
            windows::start_installer(artifact)?;
            Ok(Installed::InstallerStarted)
        }
        InstallKind::MacBundle { app } => {
            macos::swap_bundle(artifact, app)?;
            Ok(Installed::Relaunch(macos::relaunch(app)))
        }
        InstallKind::SystemPackage => Err(InstallError::NotSelfUpdating(
            "your package manager (apt, dnf)",
        )),
        InstallKind::Flatpak => Err(InstallError::NotSelfUpdating("Flathub")),
        InstallKind::Portable => Err(InstallError::NotSelfUpdating("you (a portable copy)")),
    }
}
