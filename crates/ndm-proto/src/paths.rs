//! Where everything lives. One [`Paths`] value is shared by the daemon and its
//! clients so they always agree; `NDM_HOME` (or [`Paths::in_home`]) moves the
//! whole tree, which is what tests and portable installs use.

use std::path::{Path, PathBuf};

/// Per-user locations used by the daemon and its clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// Job database.
    pub db: PathBuf,
    /// Content-addressed cache directory.
    pub cache_dir: PathBuf,
    /// Unix socket path, or the Windows named pipe name (`\\.\pipe\ndm-<user>`).
    pub endpoint: PathBuf,
    /// File holding the bootstrap bearer token (mode 0600).
    pub token_file: PathBuf,
    /// Directory of the rolling daemon log.
    pub log_dir: PathBuf,
}

impl Paths {
    /// Everything under `home`: `ndm.db`, `cache/`, `run/ndm.sock`, `bootstrap-token`, `logs/`.
    /// Keep `home` short on Unix: socket paths are limited to about 100 bytes.
    pub fn in_home(home: &Path) -> Self {
        Self {
            db: home.join("ndm.db"),
            cache_dir: home.join("cache"),
            endpoint: endpoint_in(home),
            token_file: home.join("bootstrap-token"),
            log_dir: home.join("logs"),
        }
    }

    /// The default per-user locations (XDG directories on Linux, `Application
    /// Support` on macOS, `AppData` on Windows).
    pub fn for_user() -> Option<Self> {
        let dirs = directories::ProjectDirs::from("dev", "ndm", "ndm")?;
        #[cfg(windows)]
        let endpoint = pipe_name_for(&std::env::var("USERNAME").unwrap_or_default());
        #[cfg(not(windows))]
        let endpoint = match dirs.runtime_dir() {
            Some(run) => run.join("ndm.sock"),
            None => endpoint_in(dirs.data_dir()),
        };
        Some(Self {
            db: dirs.data_dir().join("ndm.db"),
            cache_dir: dirs.cache_dir().to_path_buf(),
            endpoint,
            token_file: dirs.config_dir().join("bootstrap-token"),
            log_dir: dirs
                .state_dir()
                .map_or_else(|| dirs.data_local_dir().join("logs"), Path::to_path_buf),
        })
    }

    /// This device's private keys in NDM Mesh, beside the token file. Made when the first
    /// device is paired.
    pub fn mesh_identity(&self) -> PathBuf {
        self.token_file.with_file_name("mesh-identity.json")
    }

    /// Where the desktop app listens for a second launch (`ndm-desktop.sock`
    /// beside the daemon's socket, so it has the same `0700` directory; on
    /// Windows a second pipe named after the daemon's).
    pub fn app_endpoint(&self) -> PathBuf {
        #[cfg(unix)]
        {
            self.endpoint.with_file_name("ndm-desktop.sock")
        }
        #[cfg(windows)]
        {
            PathBuf::from(format!("{}-app", self.endpoint.display()))
        }
    }

    /// `home` if given, else `NDM_HOME`, else the per-user defaults.
    pub fn resolve(home: Option<&Path>) -> Option<Self> {
        match home {
            Some(h) => Some(Self::in_home(h)),
            None => match std::env::var_os("NDM_HOME").filter(|v| !v.is_empty()) {
                Some(h) => Some(Self::in_home(Path::new(&h))),
                None => Self::for_user(),
            },
        }
    }
}

#[cfg(unix)]
fn endpoint_in(home: &Path) -> PathBuf {
    home.join("run").join("ndm.sock")
}

#[cfg(windows)]
fn endpoint_in(home: &Path) -> PathBuf {
    // Pipe names are global: derive one from the home directory so two homes never collide.
    pipe_name_for(&home.to_string_lossy())
}

#[cfg(windows)]
fn pipe_name_for(seed: &str) -> PathBuf {
    let hash = seed.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    PathBuf::from(format!(r"\\.\pipe\ndm-{hash:016x}"))
}

/// Read a token file written by the daemon (trailing whitespace ignored).
pub fn read_token_file(path: &Path) -> std::io::Result<String> {
    Ok(std::fs::read_to_string(path)?.trim().to_owned())
}

/// Where the token of an agent is kept, beside the bootstrap token. `None` when `name`
/// is not made of letters, digits, `-` and `_` (it becomes a file name).
pub fn agent_token_file(bootstrap: &Path, name: &str) -> Option<PathBuf> {
    let plain = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    plain.then(|| {
        bootstrap
            .with_file_name("agents")
            .join(format!("{name}.token"))
    })
}

/// Write `contents` to `path` so that it is never visible with wider than
/// owner-only permissions: created `0600` under a temporary name, then renamed.
pub fn write_private_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        create_private_dir(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(contents)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    if dir.exists() {
        return Ok(());
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_contains_everything() {
        let p = Paths::in_home(Path::new("/tmp/h"));
        for f in [&p.db, &p.cache_dir, &p.token_file, &p.log_dir] {
            assert!(f.starts_with("/tmp/h"), "{f:?}");
        }
        #[cfg(unix)]
        {
            assert!(p.endpoint.starts_with("/tmp/h"));
            assert_eq!(
                p.app_endpoint(),
                Path::new("/tmp/h/run/ndm-desktop.sock"),
                "beside the daemon's socket, in its private directory"
            );
        }
    }
}
