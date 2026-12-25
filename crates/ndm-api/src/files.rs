//! What the daemon does to files on the user's behalf: move to the trash,
//! bring back from the trash, delete for good. A trait so tests can use a
//! scratch directory instead of the real trash.

use std::io;
use std::path::Path;

/// File operations behind `DELETE /jobs/{id}` and `POST /jobs/{id}/restore`.
pub trait FileOps: Send + Sync {
    /// Move `path` to the trash (recoverable).
    fn trash(&self, path: &Path) -> io::Result<()>;
    /// Put the most recently trashed file that came from `path` back there.
    fn restore(&self, path: &Path) -> io::Result<()>;
    /// Whether [`FileOps::restore`] works on this platform.
    fn can_restore(&self) -> bool;
}

/// The operating system's trash (freedesktop trash, Windows recycle bin,
/// macOS Trash). macOS cannot restore programmatically, so there is no undo there.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemFiles;

#[cfg(not(target_os = "android"))]
fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

impl FileOps for SystemFiles {
    #[cfg(not(target_os = "android"))]
    fn trash(&self, path: &Path) -> io::Result<()> {
        trash::delete(path).map_err(other)
    }

    #[cfg(target_os = "android")]
    fn trash(&self, _path: &Path) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "there is no trash for files on Android",
        ))
    }

    #[cfg(any(
        target_os = "windows",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    ))]
    fn restore(&self, path: &Path) -> io::Result<()> {
        use trash::os_limited;
        let mut items: Vec<_> = os_limited::list()
            .map_err(other)?
            .into_iter()
            .filter(|i| i.original_path() == path)
            .collect();
        items.sort_by_key(|i| i.time_deleted);
        let item = items
            .pop()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not found in the trash"))?;
        os_limited::restore_all([item]).map_err(other)
    }

    #[cfg(not(any(
        target_os = "windows",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    )))]
    fn restore(&self, _path: &Path) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "restoring from the trash is not supported on this platform",
        ))
    }

    fn can_restore(&self) -> bool {
        cfg!(any(
            target_os = "windows",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))
    }
}
