//! Per-user service install / uninstall / status through the `service-manager`
//! crate: a systemd **user** unit on Linux, a launchd **agent** on macOS.
//!
//! Windows: `service-manager` only supports system-wide services there
//! (`sc.exe`, needs an administrator and a service-aware binary), not
//! per-user ones. We refuse with an explanation instead of installing
//! something that cannot work; start-at-login for Windows is handled by the
//! desktop shell (a per-user `Run` entry, M1 item 3) which starts `ndm daemon`.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

use service_manager::{
    RestartPolicy, ServiceInstallCtx, ServiceLabel, ServiceLevel, ServiceManager, ServiceStartCtx,
    ServiceStatus, ServiceStatusCtx, ServiceStopCtx, ServiceUninstallCtx,
};

/// What to run as the service.
#[derive(Debug, Clone)]
pub struct ServiceSpec {
    /// The `ndm` executable.
    pub exe: PathBuf,
    /// Arguments placed before `daemon` (e.g. `--home DIR`).
    pub global_args: Vec<OsString>,
}

/// Reported by [`status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceState {
    /// No unit/agent is installed.
    NotInstalled,
    /// Installed and running.
    Running,
    /// Installed but not running (with the reason, if known).
    Stopped(Option<String>),
}

/// The service name: `dev.ndm.ndm-daemon` (the launchd label; systemd names its unit after it).
pub fn label() -> ServiceLabel {
    ServiceLabel {
        qualifier: Some("dev".into()),
        organization: Some("ndm".into()),
        application: "ndm-daemon".into(),
    }
}

fn manager() -> io::Result<Box<dyn ServiceManager>> {
    if cfg!(windows) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows has no per-user service: the service-manager crate only supports \
             system-wide services there. The NDM desktop app starts the daemon at login \
             instead; run `ndm daemon` manually until then.",
        ));
    }
    let mut m = <dyn ServiceManager>::native()?;
    m.set_level(ServiceLevel::User)?;
    if !m.available()? {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the system's service manager is not available",
        ));
    }
    Ok(m)
}

/// Install the per-user service (started at login, restarted on failure) and start it now if `start`.
pub fn install(spec: &ServiceSpec, start: bool) -> io::Result<()> {
    let m = manager()?;
    let mut args = spec.global_args.clone();
    args.push("daemon".into());
    m.install(ServiceInstallCtx {
        label: label(),
        program: spec.exe.clone(),
        args,
        contents: None,
        username: None,
        working_directory: None,
        environment: None,
        autostart: true,
        // A clean exit (`ndm daemon stop`) stays stopped; crashes come back.
        restart_policy: RestartPolicy::OnFailure {
            delay_secs: Some(5),
            max_retries: None,
            reset_after_secs: None,
        },
    })?;
    if start {
        m.start(ServiceStartCtx { label: label() })?;
    }
    Ok(())
}

/// Stop and remove the per-user service.
pub fn uninstall() -> io::Result<()> {
    let m = manager()?;
    // Not running is fine.
    let _ = m.stop(ServiceStopCtx { label: label() });
    m.uninstall(ServiceUninstallCtx { label: label() })
}

/// Ask the service manager about the service.
pub fn status() -> io::Result<ServiceState> {
    let m = manager()?;
    Ok(match m.status(ServiceStatusCtx { label: label() })? {
        ServiceStatus::NotInstalled => ServiceState::NotInstalled,
        ServiceStatus::Running => ServiceState::Running,
        ServiceStatus::Stopped(why) => ServiceState::Stopped(why),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn label_is_stable() {
        assert_eq!(super::label().to_qualified_name(), "dev.ndm.ndm-daemon");
    }
}
