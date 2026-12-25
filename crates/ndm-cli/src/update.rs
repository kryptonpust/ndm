//! `ndm update check | apply | set`: the updater from the command line. The sentences
//! come from `ndm-view`'s strings, the same ones the desktop app shows.

use std::process::ExitCode;

use anyhow::Result;
use clap::Subcommand;
use ndm_proto::Paths;
use ndm_update::{CheckResult, Config, HowToUpdate, Installed, Release, UpdateError, Updater};
use ndm_view::{Strings, UpdateHow, UpdateState};

/// Subcommands of `ndm update`.
#[derive(Subcommand)]
pub enum UpdateCmd {
    /// Ask whether a newer version exists (one request; nothing is installed).
    Check,
    /// Check, then download, verify and install the update (AppImage, Windows, macOS).
    /// `.deb` and Flatpak installs are updated by their package manager instead.
    Apply,
    /// Show or change the update settings.
    Set {
        /// Check automatically once a day: `on` or `off`.
        #[arg(long, value_parser = ["on", "off"])]
        auto: Option<String>,
        /// Release channel: `stable` or `beta`.
        #[arg(long, value_parser = ["stable", "beta"])]
        channel: Option<String>,
    },
}

fn say(state: &UpdateState) {
    println!("{}", state.view(&Strings::en_us()).text);
}

fn failed(e: &UpdateError) -> ExitCode {
    say(&UpdateState::Failed {
        kind: e.kind().key().to_owned(),
    });
    eprintln!("  ({e})");
    ExitCode::FAILURE
}

fn how(r: &Release) -> UpdateHow {
    match &r.how {
        HowToUpdate::Download(_) => UpdateHow::Install,
        HowToUpdate::PackageManager(w) => UpdateHow::PackageManager((*w).to_owned()),
        HowToUpdate::Manual => UpdateHow::Manual,
        HowToUpdate::NoBuild => UpdateHow::NoBuild,
    }
}

pub async fn command(paths: &Paths, cmd: &UpdateCmd) -> Result<ExitCode> {
    let config_dir = paths.token_file.parent().unwrap_or(&paths.cache_dir);
    let data_dir = paths.db.parent().unwrap_or(&paths.cache_dir);
    let cfg = match Config::production(config_dir, data_dir) {
        Ok(c) => c,
        Err(e) => return Ok(failed(&e)),
    };
    // No update key in this build: stop here, before anything touches the network.
    let up = match Updater::new(cfg) {
        Ok(u) => u,
        Err(e) => return Ok(failed(&e)),
    };
    match cmd {
        UpdateCmd::Set { auto, channel } => {
            let p = up.update_prefs(|p| {
                if let Some(a) = auto {
                    p.auto_check = a == "on";
                }
                if let Some(c) = channel.as_deref().and_then(ndm_update::Channel::parse) {
                    p.channel = c;
                }
            })?;
            println!(
                "check automatically: {}\nchannel: {}",
                if p.auto_check { "on" } else { "off" },
                p.channel.as_str()
            );
            Ok(ExitCode::SUCCESS)
        }
        UpdateCmd::Check => match up.check().await {
            Ok(CheckResult::UpToDate { .. }) => {
                say(&UpdateState::UpToDate);
                Ok(ExitCode::SUCCESS)
            }
            Ok(CheckResult::Available(r)) => {
                say(&UpdateState::Available {
                    version: r.version.to_string(),
                    how: how(&r),
                });
                println!("  release notes: {}", r.notes_url);
                Ok(ExitCode::SUCCESS)
            }
            Err(e) => Ok(failed(&e)),
        },
        UpdateCmd::Apply => apply(paths, &up).await,
    }
}

async fn apply(paths: &Paths, up: &Updater) -> Result<ExitCode> {
    let release = match up.check().await {
        Ok(CheckResult::UpToDate { .. }) => {
            say(&UpdateState::UpToDate);
            return Ok(ExitCode::SUCCESS);
        }
        Ok(CheckResult::Available(r)) => r,
        Err(e) => return Ok(failed(&e)),
    };
    let version = release.version.to_string();
    if !matches!(release.how, HowToUpdate::Download(_)) {
        say(&UpdateState::Available {
            version,
            how: how(&release),
        });
        println!("  release notes: {}", release.notes_url);
        return Ok(ExitCode::SUCCESS);
    }
    let mut last = 101u8;
    let file = match up
        .download(&release, |done, total| {
            let pct = u8::try_from((done * 100).checked_div(total).unwrap_or(0)).unwrap_or(100);
            if pct / 10 != last / 10 {
                last = pct;
                eprintln!(
                    "{}",
                    Strings::en_us().f(
                        "update-downloading",
                        &[
                            ("version", version.as_str().into()),
                            ("percent", u64::from(pct).into())
                        ]
                    )
                );
            }
        })
        .await
    {
        Ok(f) => f,
        Err(e) => return Ok(failed(&e)),
    };
    let installed = match up.install(&release, &file, Vec::new()).await {
        Ok(i) => i,
        Err(e) => return Ok(failed(&e)),
    };
    let _ = std::fs::remove_file(&file);
    match installed {
        Installed::Relaunch(_) => {
            // The daemon must run the new code: stop it; the next NDM start brings up the new one.
            stop_daemon(paths).await;
            say(&UpdateState::Ready {
                version: release.version.to_string(),
            });
        }
        Installed::InstallerStarted => say(&UpdateState::InstallerStarted {
            version: release.version.to_string(),
        }),
    }
    Ok(ExitCode::SUCCESS)
}

async fn stop_daemon(paths: &Paths) {
    use ndm_client::{Client, ClientConfig};
    if let Ok(c) = Client::connect(ClientConfig::new(paths)).await
        && let Err(e) = c.shutdown_and_wait().await
    {
        eprintln!("  (couldn't stop the running daemon: {e})");
    }
}
