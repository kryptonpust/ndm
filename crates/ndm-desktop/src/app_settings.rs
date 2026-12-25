//! Settings that belong to this app and not to the daemon: what the window
//! and the tray do, and whether a link may skip the add dialog. They live in
//! `app-settings.json` next to the other per-user files (mode 0600).
//!
//! Why not the daemon's `/settings`? Any token (a browser extension's, an
//! agent's) may call it; "add links without asking" must not be switchable by
//! anything but the person in this window.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// What is stored. Unknown or missing fields take their defaults, so a file
/// from an older or newer build still loads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    /// Show the tray icon (needs a restart to change).
    pub show_tray: bool,
    /// Start with the window hidden (only with a tray icon).
    pub start_hidden: bool,
    /// A link from the browser or the system opens the add dialog first. Off:
    /// it is added at once, into the default folder.
    pub ask_before_adding: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            show_tray: true,
            start_hidden: false,
            ask_before_adding: true,
        }
    }
}

fn path() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("NDM_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(h).join("app-settings.json"));
    }
    let dirs = directories::ProjectDirs::from("dev", "ndm", "ndm")?;
    Some(dirs.config_dir().join("app-settings.json"))
}

impl AppSettings {
    /// Read the file; defaults when it is missing or unreadable.
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Write the file (created `0600`, replaced atomically).
    pub fn save(&self) -> Result<(), String> {
        let p = path().ok_or_else(|| "Couldn't find your settings folder.".to_owned())?;
        write_private(
            &p,
            &serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("Couldn't save settings: {e}"))
    }
}

fn write_private(p: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = p.with_extension("json.tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_ask_first() {
        let d = AppSettings::default();
        assert!(d.ask_before_adding && d.show_tray && !d.start_hidden);
    }

    #[test]
    fn partial_and_future_files_load() {
        let s: AppSettings =
            serde_json::from_str(r#"{"ask_before_adding": false, "from_the_future": 1}"#).unwrap();
        assert!(!s.ask_before_adding);
        assert!(s.show_tray);
    }

    #[cfg(unix)]
    #[test]
    fn written_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub").join("app-settings.json");
        write_private(&p, b"{}").unwrap();
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
