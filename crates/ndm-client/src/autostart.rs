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

fn spawn_detached(auto: &AutoStart) -> std::io::Result<std::process::Child> {
    let mut cmd = Command::new(&auto.exe);
    cmd.args(&auto.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Own process group: a Ctrl-C aimed at the CLI must not kill the daemon.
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
    cmd.spawn()
}
