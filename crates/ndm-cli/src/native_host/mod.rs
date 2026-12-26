//! `ndm native-host`: the program the browser extension talks to (Chrome and
//! Firefox native messaging), and its per-user installation.
//!
//! The browser starts the host with no way to pass our options, so
//! `install` writes a small launcher script that runs
//! `ndm [--home ...] native-host run` and points the browser's manifest at it.

mod crx;
mod extension;
mod frame;
mod host;
pub mod install;
mod request;
mod summary;
mod system;

use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use ndm_client::{AutoStart, Paths};

use crate::{Cli, absolute};

pub use install::Browser;

/// `ndm native-host ...`
#[derive(Subcommand)]
pub enum NativeHostCmd {
    /// Talk to a browser extension on standard input and output (started by
    /// the browser, not by hand). Extra arguments are the ones browsers add.
    Run {
        /// Also serve this Chrome-family extension id (written by `install --extension-id`).
        #[arg(long, value_name = "ID")]
        extension_id: Vec<String>,
        /// Whatever the browser passes (Chrome: the extension's origin).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        caller: Vec<String>,
        /// Where the desktop app is (default: next to this program).
        #[arg(long, hide = true, value_name = "FILE")]
        app: Option<std::path::PathBuf>,
    },
    /// Tell browsers where the host is, so the extension can reach NDM.
    Install(InstallArgs),
    /// Remove what `install` wrote.
    Uninstall(UninstallArgs),
    /// Add the extension to a browser. Chrome on Linux takes it from NDM (the
    /// system asks for the password); others need a few steps by hand, printed here.
    AddExtension {
        /// The browser.
        #[arg(long, value_enum)]
        browser: Browser,
    },
    /// Take away what `add-extension` set up.
    RemoveExtension {
        /// The browser.
        #[arg(long, value_enum)]
        browser: Browser,
    },
    /// Say, one JSON object per line, how each browser stands (`{"browser",
    /// "name","detected","installed","one_click","state","update","folder"}`).
    /// Used by the desktop app.
    Status,
}

/// Arguments of `ndm native-host install`.
#[derive(clap::Args)]
pub struct InstallArgs {
    /// Install for this browser (repeatable). Default: every supported browser found.
    #[arg(long, value_enum)]
    pub browser: Vec<Browser>,
    /// Write the manifest into this directory instead of the browser's own
    /// (a throwaway profile's `NativeMessagingHosts`). Needs exactly one `--browser`.
    #[arg(long, value_name = "DIR")]
    pub dir: Option<std::path::PathBuf>,
    /// Also allow this Chrome-family extension id (for an unpacked build
    /// without the development key, or the store build).
    #[arg(long, value_name = "ID")]
    pub extension_id: Vec<String>,
}

/// Arguments of `ndm native-host uninstall`.
#[derive(clap::Args)]
pub struct UninstallArgs {
    /// Remove for this browser (repeatable). Default: every supported browser.
    #[arg(long, value_enum)]
    pub browser: Vec<Browser>,
    /// Remove the manifest from this directory (see `install --dir`).
    #[arg(long, value_name = "DIR")]
    pub dir: Option<std::path::PathBuf>,
}

pub async fn command(cli: &Cli, paths: Paths, cmd: &NativeHostCmd) -> Result<ExitCode> {
    match cmd {
        NativeHostCmd::Run {
            extension_id,
            caller,
            app,
        } => run_host(cli, paths, extension_id, caller, app.clone()).await,
        NativeHostCmd::Install(a) => install::install(cli, a),
        NativeHostCmd::Uninstall(a) => install::uninstall(cli, a),
        NativeHostCmd::AddExtension { browser } => install::add_extension(cli, *browser),
        NativeHostCmd::RemoveExtension { browser } => install::remove_extension(cli, *browser),
        NativeHostCmd::Status => install::status(cli),
    }
}

async fn run_host(
    cli: &Cli,
    paths: Paths,
    extra_ids: &[String],
    caller: &[String],
    app: Option<std::path::PathBuf>,
) -> Result<ExitCode> {
    // Chrome passes the caller's origin; refuse anyone but our extension.
    // (Chrome checks the manifest's allowed_origins already; this is a second lock.)
    if let Some(origin) = caller.iter().find(|a| a.starts_with("chrome-extension://"))
        && !install::origin_allowed(origin, extra_ids)
    {
        bail!("the extension at {origin} is not one this host serves");
    }
    let exe = std::env::current_exe().context("locating the ndm executable")?;
    let autostart = AutoStart::new(exe, crate::remote::daemon_args(cli)?);
    let home = cli.home.as_deref().map(absolute).transpose()?;
    let ctx = Arc::new(host::Ctx::new(
        paths,
        Some(autostart),
        home,
        app,
        install::data_dir(cli).ok(),
    ));
    let ended = host::serve(std::io::stdin(), std::io::stdout(), ctx).await;
    match ended {
        host::Ended::Closed => Ok(ExitCode::SUCCESS),
        host::Ended::Broken(why) => {
            eprintln!("native host stopped: {why}");
            Ok(ExitCode::FAILURE)
        }
    }
}
