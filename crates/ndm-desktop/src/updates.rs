//! The app's side of updating: runs `ndm-update` on the bridge's runtime and reports
//! plain [`UpdateState`]s (words come from `ndm-view`). The Settings screen only needs
//! [`UpdateCmd`] / [`UpdateMsg`]: "Check for updates automatically" is
//! `UpdateCmd::SetAuto`, the channel `UpdateCmd::SetChannel`, the button `UpdateCmd::Check`.
//!
//! A check is made at most once a day (with jitter; `Prefs::due`) unless switched off,
//! first a minute after start-up. Nothing is downloaded until the person says so.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ndm_client::{Client, Paths};
use ndm_update::{
    CheckResult, Config, HowToUpdate, Installed, Relaunch, Release, UpdateError, Updater,
};
use ndm_view::{UpdateHow, UpdateState};
use tokio::sync::mpsc::UnboundedSender;

use crate::bridge::Msg;

/// What the UI asks of the updater.
#[derive(Debug, Clone)]
pub enum UpdateCmd {
    /// Check now.
    Check,
    /// Download, verify and install the update found by the last check.
    Install,
    /// Stop the daemon, start the new version and quit.
    Restart,
    /// "Check for updates automatically" (used by the Settings screen).
    SetAuto(bool),
    /// `stable` or `beta` (used by the Settings screen).
    SetChannel(String),
    /// Read the settings again (sent once at start-up and after a change).
    LoadPrefs,
}

/// What the updater tells the UI.
#[derive(Debug)]
pub enum UpdateMsg {
    /// Where the updater is (see `UpdateState::view`).
    State(UpdateState),
    /// The saved settings: `(check automatically, channel)`.
    Prefs(bool, String),
    /// The app must quit now (a Windows installer is about to replace it, or the new
    /// version was started).
    Quit,
}

#[derive(Default)]
struct Pending {
    release: Option<Release>,
    relaunch: Option<Relaunch>,
}

/// The updater as the bridge uses it.
pub struct Updates {
    up: Result<Arc<Updater>, String>,
    tx: UnboundedSender<Msg>,
    pending: Mutex<Pending>,
    paths: Paths,
}

impl Updates {
    pub fn new(paths: &Paths, tx: UnboundedSender<Msg>) -> Arc<Self> {
        let config_dir = paths.token_file.parent().unwrap_or(&paths.cache_dir);
        let data_dir = paths.db.parent().unwrap_or(&paths.cache_dir);
        let up = Config::production(config_dir, data_dir)
            .and_then(Updater::new)
            .map(Arc::new)
            .map_err(|e| e.kind().key().to_owned());
        Arc::new(Self {
            up,
            tx,
            pending: Mutex::default(),
            paths: paths.clone(),
        })
    }

    fn send(&self, m: UpdateMsg) {
        let _ = self.tx.send(Msg::Update(m));
    }

    fn state(&self, s: UpdateState) {
        self.send(UpdateMsg::State(s));
    }

    fn failed(&self, e: &UpdateError) {
        tracing::warn!("update: {e}");
        self.state(UpdateState::Failed {
            kind: e.kind().key().to_owned(),
        });
    }

    /// The once-a-day check; call from a spawned task.
    pub async fn auto_loop(self: Arc<Self>) {
        let Ok(up) = &self.up else { return };
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            if up.due(ndm_update::now()) {
                self.check(false).await;
            }
            tokio::time::sleep(Duration::from_secs(15 * 60)).await;
        }
    }

    async fn check(&self, manual: bool) {
        let Ok(up) = &self.up else {
            if manual {
                self.state(UpdateState::Failed {
                    kind: self.up.as_ref().err().cloned().unwrap_or_default(),
                });
            }
            return;
        };
        if manual {
            self.state(UpdateState::Checking);
        }
        match up.check().await {
            Ok(CheckResult::UpToDate { .. }) => {
                if manual {
                    self.state(UpdateState::UpToDate);
                }
            }
            Ok(CheckResult::Available(r)) => {
                let how = match &r.how {
                    HowToUpdate::Download(_) => UpdateHow::Install,
                    HowToUpdate::PackageManager(w) => UpdateHow::PackageManager((*w).to_owned()),
                    HowToUpdate::Manual => UpdateHow::Manual,
                    HowToUpdate::NoBuild => UpdateHow::NoBuild,
                };
                self.state(UpdateState::Available {
                    version: r.version.to_string(),
                    how,
                });
                if let Ok(mut p) = self.pending.lock() {
                    p.release = Some(r);
                }
            }
            // An unattended check that fails stays quiet; a person who asked is told.
            Err(e) if manual => self.failed(&e),
            Err(e) => tracing::info!("automatic update check: {e}"),
        }
    }

    async fn install(&self) {
        let Ok(up) = &self.up else { return };
        let release = self.pending.lock().ok().and_then(|p| p.release.clone());
        let Some(release) = release else { return };
        let version = release.version.to_string();
        let mut last = 101u8;
        let tx = self.tx.clone();
        let v2 = version.clone();
        let file = up
            .download(&release, move |done, total| {
                let pct = u8::try_from((done * 100).checked_div(total).unwrap_or(0)).unwrap_or(100);
                if pct != last {
                    last = pct;
                    let _ = tx.send(Msg::Update(UpdateMsg::State(UpdateState::Downloading {
                        version: v2.clone(),
                        percent: pct,
                    })));
                }
            })
            .await;
        let file: PathBuf = match file {
            Ok(f) => f,
            Err(e) => return self.failed(&e),
        };
        let installed = up.install(&release, &file, Vec::new()).await;
        let _ = std::fs::remove_file(&file);
        match installed {
            Ok(Installed::Relaunch(r)) => {
                if let Ok(mut p) = self.pending.lock() {
                    p.relaunch = Some(r);
                }
                self.state(UpdateState::Ready { version });
            }
            Ok(Installed::InstallerStarted) => {
                self.state(UpdateState::InstallerStarted { version });
                tokio::time::sleep(Duration::from_secs(2)).await;
                self.send(UpdateMsg::Quit);
            }
            Err(e) => self.failed(&e),
        }
    }

    /// The daemon must run the new code: stop it (the new app starts a matching one),
    /// start the new app a moment after this one has quit.
    async fn restart(&self, client: Option<Client>) {
        let relaunch = self.pending.lock().ok().and_then(|mut p| p.relaunch.take());
        let Some(relaunch) = relaunch else { return };
        let client = match client {
            Some(c) => Some(c),
            None => Client::connect(ndm_client::ClientConfig::new(&self.paths))
                .await
                .ok(),
        };
        if let Some(c) = client
            && let Err(e) = c.shutdown_and_wait().await
        {
            tracing::warn!("couldn't stop the daemon for the update: {e}");
        }
        match relaunch.spawn_delayed(2) {
            Ok(()) => self.send(UpdateMsg::Quit),
            Err(e) => {
                tracing::warn!("couldn't start the new version: {e}");
                self.state(UpdateState::Failed {
                    kind: "install".into(),
                });
            }
        }
    }

    fn send_prefs(&self) {
        if let Ok(up) = &self.up {
            let p = up.prefs();
            self.send(UpdateMsg::Prefs(
                p.auto_check,
                p.channel.as_str().to_owned(),
            ));
        }
    }

    /// Handle one command (spawned by the bridge).
    pub async fn handle(self: Arc<Self>, cmd: UpdateCmd, client: Option<Client>) {
        match cmd {
            UpdateCmd::Check => self.check(true).await,
            UpdateCmd::Install => self.install().await,
            UpdateCmd::Restart => self.restart(client).await,
            UpdateCmd::LoadPrefs => self.send_prefs(),
            UpdateCmd::SetAuto(on) => {
                if let Ok(up) = &self.up {
                    let _ = up.update_prefs(|p| p.auto_check = on);
                }
                self.send_prefs();
            }
            UpdateCmd::SetChannel(c) => {
                if let (Ok(up), Some(ch)) = (&self.up, ndm_update::Channel::parse(&c)) {
                    let _ = up.update_prefs(|p| {
                        p.channel = ch;
                        // The next automatic check is for the new channel.
                        p.next_check_at = None;
                    });
                }
                self.send_prefs();
            }
        }
    }
}
