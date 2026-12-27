//! Starting the daemon when a client finds none.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ndm_proto::VersionInfo;

use crate::ClientError;
use crate::http::fetch_version;

/// How to start the daemon.
#[derive(Debug, Clone)]
pub struct AutoStart {
    /// The `ndm` executable.
    pub exe: PathBuf,
    /// Its arguments, e.g. `["--home", "/x", "daemon"]`.
    pub args: Vec<OsString>,
    /// How long to wait for the socket to answer.
    pub timeout: Duration,
}

impl AutoStart {
    /// Run `exe args...`, waiting up to 10 seconds.
    pub fn new(exe: impl Into<PathBuf>, args: Vec<OsString>) -> Self {
        Self {
            exe: exe.into(),
            args,
            timeout: Duration::from_secs(10),
        }
    }
}

/// Grace period once the spawned daemon has exited: another client may have
/// started one at the same moment and ours lost the single-instance race.
const LOST_RACE_GRACE: Duration = Duration::from_secs(2);

/// Spawn the daemon detached and wait until it answers `GET /version`.
pub(crate) async fn start_and_wait(
    auto: &AutoStart,
    endpoint: &Path,
) -> Result<VersionInfo, ClientError> {
    let mut child = spawn_detached(auto)
        .map_err(|e| ClientError::AutoStart(format!("{}: {e}", auto.exe.display())))?;
    let deadline = Instant::now() + auto.timeout;
    let mut exited: Option<(std::process::ExitStatus, Instant)> = None;
    loop {
        match fetch_version(endpoint).await {
            Ok(v) => {
                // Reap the child when it ends; the daemon outlives us.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(v);
            }
            Err(e) if e.is_not_running() => {}
            Err(e) => return Err(e),
        }
        if exited.is_none()
            && let Ok(Some(status)) = child.try_wait()
        {
            exited = Some((status, Instant::now()));
        }
        let give_up = match &exited {
            Some((status, at)) => !status.success() && at.elapsed() > LOST_RACE_GRACE,
            None => false,
        };
        if give_up || Instant::now() >= deadline {
            let why = match exited {
                Some((status, _)) => format!(
                    "the daemon exited with {status}; see its log file (`ndm daemon` in a terminal shows the error)"
                ),
                None => format!("it did not answer within {:?}", auto.timeout),
            };
            return Err(ClientError::AutoStart(why));
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

/// Set for the go-between that `start_apart` describes.
#[cfg(windows)]
const APART: &str = "NDM_START_APART";

/// `ndm` calls this before anything else. On Windows a program passes on every handle that it
/// was itself given as inheritable, so a daemon started by `ndm get | more` would hold that pipe
/// and `more` would wait for as long as the daemon runs. `spawn_detached` therefore starts
/// `ndm` once without passing on any handle, marked with `NDM_START_APART`; that go-between has nothing
/// to leak, and starts the daemon with a proper (null) input and output.
///
/// The go-between must not print: the numbers it has for its output belong to no handle, or
/// later to any other file. It stays until the daemon has had its time to start, so that whoever
/// waits for it learns of a daemon that ends at once.
#[cfg(windows)]
pub fn start_apart() -> Option<std::process::ExitCode> {
    use std::process::ExitCode;
    std::env::var_os(APART)?;
    let mut cmd = Command::new(std::env::current_exe().ok()?);
    cmd.args(std::env::args_os().skip(1)).env_remove(APART);
    let Ok(mut daemon) = detached(&mut cmd).spawn() else {
        return Some(ExitCode::FAILURE);
    };
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if let Ok(Some(status)) = daemon.try_wait() {
            let code = status.code().and_then(|c| u8::try_from(c).ok());
            return Some(code.map_or(ExitCode::FAILURE, ExitCode::from));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Some(ExitCode::SUCCESS)
}

/// Only Windows needs a go-between.
#[cfg(not(windows))]
pub fn start_apart() -> Option<std::process::ExitCode> {
    None
}

fn spawn_detached(auto: &AutoStart) -> std::io::Result<std::process::Child> {
    let mut cmd = Command::new(&auto.exe);
    cmd.args(&auto.args);
    detached(&mut cmd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Needs Rust 1.101 (rust-toolchain.toml); Flatpak builds with its own Rust, for Linux only.
        #[allow(clippy::incompatible_msrv)]
        cmd.env(APART, "1").inherit_handles(false);
    }
    cmd.spawn()
}

/// No terminal, no input and output, and no Ctrl-C that is meant for its starter.
fn detached(cmd: &mut Command) -> &mut Command {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    cmd
}
