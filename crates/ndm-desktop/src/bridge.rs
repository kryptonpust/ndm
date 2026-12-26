//! The link between the app and the daemon: a background thread with its own
//! tokio runtime runs `ndm-client`, turns what it hears into [`ndm_view::Input`]s
//! and sends them over a channel that the UI awaits on GPUI's executor (no
//! runtime bridging is needed, as the S1 spike showed). Commands go the other way.

mod devices;

pub use devices::{DeviceCmd, DeviceMsg};

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ndm_automation::TimeZone;
use ndm_automation::jiff::Timestamp;
use ndm_client::{
    AutoStart, AutomationView, Client, ClientConfig, ClientError, DeleteMode, FileFate, Paths,
    Settings, StreamItem,
};
use ndm_types::automation::{
    ConditionDefaults, JobAutomation, JobWindow, NewWatchFolder, NewWindow, TimeWindow, Weekdays,
};
use ndm_types::{JobRequest, Source};
use ndm_view::{Input, wire};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// What the bridge tells the UI.
#[derive(Debug)]
pub enum Msg {
    /// About the person's other devices.
    Devices(Box<DeviceMsg>),
    /// Something for the list model.
    Input(Input),
    /// The daemon's settings (default folder, policy).
    Settings(Box<Settings>),
    /// The Automation page's data: windows, default conditions, watched folders.
    Automation(Box<AutomationView>),
    /// A command failed; the text is in words.
    Error(String),
    /// Result of an add request: `Ok(())` or the reason.
    AddResult(Result<(), String>),
    /// The file list of the torrent in the add dialog: `(name, files)` or the reason.
    /// The file list of a torrent: its name, its files and whether it is private.
    Preview(Result<(String, Vec<ndm_view::PickFile>, bool), String>),
    /// What a video in pieces offers, for the add dialog.
    Video {
        /// The address that was asked about.
        url: String,
        /// Its qualities, or why they could not be read.
        found: Result<ndm_types::HlsInfo, String>,
    },
    /// A job left the list; says what happened to its file.
    Deleted {
        /// The job's daemon key.
        key: String,
        /// The file was moved to the trash.
        trashed: bool,
        /// "Undo" can bring the job and its file back.
        undoable: bool,
    },
    /// A problem retrying cannot fix (incompatible daemon).
    Fatal(String),
    /// The updater's state and settings.
    Update(crate::updates::UpdateMsg),
    /// What the system says about link handlers and browsers (Settings).
    System(Box<SystemInfo>),
    /// A job's schedule, as the daemon has it (`None`: none).
    JobSchedule {
        /// The job's daemon key.
        key: String,
        /// Its schedule and conditions.
        auto: Option<JobAutomation>,
    },
}

/// Link handlers and the browsers' native host, as the system has them.
#[derive(Debug, Clone, Default)]
pub struct SystemInfo {
    /// Who opens magnet links and `.torrent` files.
    pub links: ndm_view::LinksInput,
    /// The browsers.
    pub browsers: Vec<ndm_view::BrowserInput>,
}

/// A change to the daemon's settings: only what is `Some` is replaced, on top of
/// what the daemon has now (so a second client's change is not undone).
#[derive(Debug, Clone, Default)]
pub struct SettingsPatch {
    /// Default folder (`Some(None)` = the system's).
    pub download_dir: Option<Option<String>>,
    /// Downloads at the same time.
    pub max_jobs: Option<u32>,
    /// Connections per download.
    pub connections: Option<u32>,
    /// Global speed limit.
    pub speed: Option<Option<u64>>,
    /// Torrent seeding.
    pub seed: Option<ndm_types::torrent::SeedPolicy>,
    /// Torrent upload limit.
    pub upload: Option<Option<u32>>,
    /// File checks: `site_manifest` and `checksum_files`.
    pub checks: Option<ndm_proto::ChecksSettings>,
    /// Keep `yt-dlp` up to date.
    pub update_yt_dlp: Option<bool>,
}

/// What the UI asks the daemon to do. Jobs are named by their daemon key.
#[derive(Debug, Clone)]
pub enum Cmd {
    /// Something with the person's other devices.
    Devices(DeviceCmd),
    /// Add a download on another device, into its own folder.
    AddOn {
        /// Device id.
        device: String,
        /// The link.
        url: String,
        /// A `.torrent` file.
        torrent_file: Option<String>,
        /// The torrent's files (`None` = all).
        select: Option<Vec<u32>>,
        /// Of those, the first ones.
        first: Vec<u32>,
        /// The chosen quality, for a video in pieces.
        video: Option<ndm_view::VideoChoice>,
    },
    /// Ask which qualities a video in pieces offers.
    InspectVideo {
        /// Address of the playlist or manifest.
        url: String,
    },
    /// Add a download.
    Add {
        /// The link (a magnet link for a torrent; empty when `torrent_file` is set).
        url: String,
        /// Absolute folder.
        folder: String,
        /// A `.torrent` file chosen by the person.
        torrent_file: Option<String>,
        /// The torrent's files to download (`None` = all).
        select: Option<Vec<u32>>,
        /// Of those, the ones that come before the rest.
        first: Vec<u32>,
        /// "Play as soon as possible".
        play_early: bool,
        /// "All my devices".
        together: bool,
        /// When it starts and what it waits for.
        schedule: ndm_view::ScheduleRequest,
        /// The chosen quality, for a video in pieces (`None`: the usual one).
        video: Option<ndm_view::VideoChoice>,
    },
    /// Read the Automation page's data again.
    AutomationLoad,
    /// Add a download window.
    AddWindow(ndm_view::NewWindowRequest),
    /// Change the daemon's settings.
    UpdateSettings(SettingsPatch),
    /// Read link handlers and browser status.
    LoadSystem,
    /// Make NDM the default for magnet links, ndm: links and `.torrent` files.
    MakeDefault,
    /// Add the extension to a browser, or take it away (`ndm native-host`).
    NativeHost {
        /// `chrome`, `firefox`, ...
        browser: String,
        /// Install (else remove).
        install: bool,
    },
    /// Start at login on or off (the service and the app's autostart).
    StartAtLogin(bool),
    /// Download a finished or failed link again, into the same folder.
    Redownload {
        /// The link.
        url: String,
        /// Folder.
        folder: String,
    },
    /// Run the file checks of a finished download again.
    Verify(String),
    /// Remove these entries from the list (never their files).
    ClearHistory(Vec<String>),
    /// Read a job's schedule and conditions (for the details pane's editor).
    LoadJobSchedule(String),
    /// Replace a job's schedule and conditions.
    SetJobSchedule {
        /// The job's daemon key.
        key: String,
        /// What the person chose.
        schedule: ndm_view::ScheduleRequest,
    },
    /// Change a watched folder (it is removed and added again; the record of processed files stays).
    EditWatch {
        /// Id of the folder to replace.
        id: i64,
        /// The new settings.
        new: NewWatchFolder,
    },
    /// Remove a download window.
    RemoveWindow(i64),
    /// Change the conditions new downloads get.
    SetDefaults {
        /// Wait for an unmetered network.
        unmetered: bool,
        /// Wait for mains power.
        on_power: bool,
    },
    /// Watch a folder.
    AddWatch(NewWatchFolder),
    /// Stop watching a folder.
    RemoveWatch(i64),
    /// Read a torrent's file list for the add dialog (a magnet link or a `.torrent` file).
    Inspect {
        /// The magnet link.
        magnet: Option<String>,
        /// The `.torrent` file.
        torrent_file: Option<String>,
    },
    /// Open a video or audio file in a player, also while it is still being downloaded.
    Play {
        /// The job.
        key: String,
        /// Which file of a torrent (its main video if unset).
        file: Option<u32>,
    },
    /// Let all other devices help with a download that has begun, or no longer.
    Helpers {
        /// The job.
        key: String,
        /// May they?
        on: bool,
    },
    /// Fetch a video or audio file from the front, or no longer.
    PlayEarly {
        /// The job.
        key: String,
        /// The tick.
        on: bool,
    },
    /// Change which files of a torrent job are downloaded.
    SelectFiles {
        /// The job's daemon key.
        key: String,
        /// The files to download.
        files: Vec<u32>,
        /// Of those, the ones that come before the rest.
        first: Vec<u32>,
    },
    /// Set the speed limits of a job (bytes per second, `None` = no limit; both replace the old ones).
    SetLimits {
        /// The job's daemon key.
        key: String,
        /// Download limit.
        down: Option<u64>,
        /// Upload limit (torrents).
        up: Option<u64>,
    },
    /// Pause jobs (errors for jobs that cannot be paused are ignored).
    Pause(Vec<String>),
    /// Resume jobs.
    Resume(Vec<String>),
    /// Cancel a job.
    Cancel(String),
    /// Run the file checks of a finished download again ("Check again"); with
    /// `trust_new_key` also trust the key a `key_changed` result named.
    CheckAgain {
        /// The job's daemon key.
        key: String,
        /// The key id to trust as the site's signing key.
        trust_new_key: Option<String>,
    },
    /// Remove a job from the list and handle its file as `mode` says.
    Delete {
        /// The job's daemon key.
        key: String,
        /// Keep the file, move it to the trash or delete it.
        mode: DeleteMode,
    },
    /// Undo a "move to trash" of a finished download.
    Restore(String),
    /// Stop the daemon (the tray's "quit and stop downloads").
    ShutdownDaemon,
    /// Check for / install updates, change the update settings.
    Update(crate::updates::UpdateCmd),
}

/// Where to find the `ndm` executable that runs the daemon.
fn ndm_exe() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os("NDM_BIN") {
        return p.into();
    }
    let name = if cfg!(windows) { "ndm.exe" } else { "ndm" };
    if let Ok(me) = std::env::current_exe()
        && let Some(dir) = me.parent()
    {
        let sibling = dir.join(name);
        if sibling.exists() {
            return sibling;
        }
    }
    name.into()
}

fn config(paths: &Paths) -> ClientConfig {
    let args: Vec<OsString> = vec!["daemon".into()];
    ClientConfig::new(paths).with_autostart(AutoStart::new(ndm_exe(), args))
}

/// Start the bridge thread. Returns the channel ends for the UI.
pub fn spawn() -> (UnboundedReceiver<Msg>, UnboundedSender<Cmd>) {
    let (msg_tx, msg_rx) = unbounded_channel();
    let (cmd_tx, cmd_rx) = unbounded_channel();
    std::thread::Builder::new()
        .name("ndm-bridge".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build();
            match rt {
                Ok(rt) => rt.block_on(run(msg_tx, cmd_rx)),
                Err(e) => {
                    let _ = msg_tx.send(Msg::Fatal(format!(
                        "Couldn't start the network thread: {e}"
                    )));
                }
            }
        })
        .ok();
    (msg_rx, cmd_tx)
}

type Shared = Arc<Mutex<Option<Client>>>;

async fn run(tx: UnboundedSender<Msg>, mut cmds: UnboundedReceiver<Cmd>) {
    let shared: Shared = Arc::default();
    let conn = tokio::spawn(connection_loop(tx.clone(), Arc::clone(&shared)));
    let updates = Paths::resolve(None).map(|p| crate::updates::Updates::new(&p, tx.clone()));
    if let Some(u) = &updates {
        tokio::spawn(Arc::clone(u).auto_loop());
        tokio::spawn(Arc::clone(u).handle(crate::updates::UpdateCmd::LoadPrefs, None));
    }
    while let Some(cmd) = cmds.recv().await {
        let client = shared.lock().ok().and_then(|g| g.clone());
        if let Cmd::Update(u) = cmd {
            if let Some(up) = &updates {
                tokio::spawn(Arc::clone(up).handle(u, client));
            }
            continue;
        }
        let tx = tx.clone();
        tokio::spawn(async move { do_command(cmd, client, tx).await });
    }
    conn.abort();
}

fn describe(e: &ClientError) -> String {
    match e {
        ClientError::NotRunning(_) | ClientError::Io(_) => {
            "Can't reach the NDM service. Retrying\u{2026}".to_owned()
        }
        other => other.to_string(),
    }
}

async fn do_command(cmd: Cmd, client: Option<Client>, tx: UnboundedSender<Msg>) {
    // Things about this computer, not the daemon.
    match cmd {
        Cmd::LoadSystem => {
            send_system(tx).await;
        }
        Cmd::MakeDefault => {
            let r = tokio::task::spawn_blocking(|| {
                let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                let start = ndm_install::start::how_to_start(&exe);
                let env = ndm_link::register::Env::real();
                let done = ndm_link::register::make_default(&env, &start.program);
                #[cfg(target_os = "linux")]
                crate::heal::icons(&env);
                done.map_err(|e| e.to_string())
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            if let Err(e) = r {
                let _ = tx.send(Msg::Error(e));
            }
            send_system(tx).await;
        }
        Cmd::NativeHost { browser, install } => {
            // The system may be asking for the password: a second click asks no second time.
            static BUSY: AtomicBool = AtomicBool::new(false);
            if BUSY.swap(true, Ordering::AcqRel) {
                return;
            }
            let verb = if install {
                "add-extension"
            } else {
                "remove-extension"
            };
            let out = ndm_command()
                .args(["native-host", verb, "--browser", &browser])
                .stdin(std::process::Stdio::null())
                .output()
                .await;
            BUSY.store(false, Ordering::Release);
            match out {
                // 10: the person closed the password question.
                Ok(o) if o.status.success() || o.status.code() == Some(10) => {}
                Ok(o) => {
                    let why = String::from_utf8_lossy(&o.stderr).trim().to_owned();
                    let _ = tx.send(Msg::Error(format!(
                        "Couldn't {} the browser extension{}",
                        if install { "add" } else { "remove" },
                        if why.is_empty() {
                            String::new()
                        } else {
                            format!(": {why}")
                        }
                    )));
                }
                Err(e) => {
                    let _ = tx.send(Msg::Error(format!("Couldn't run ndm: {e}")));
                }
            }
            send_system(tx).await;
        }
        Cmd::StartAtLogin(on) => {
            if let Err(e) = set_start_at_login(on).await {
                let _ = tx.send(Msg::Error(e));
            }
        }
        other => do_daemon_command(other, client, tx).await,
    }
}

/// Send how links and browsers stand, and go on doing so while a browser's extension is
/// expected: it reports by leaving a file (`ndm native-host`), looked for once a second.
async fn send_system(tx: UnboundedSender<Msg>) {
    static WATCHING: AtomicBool = AtomicBool::new(false);
    let waiting = |i: &SystemInfo| -> Vec<PathBuf> {
        let dir = crate::heal::launcher_dir().unwrap_or_default();
        i.browsers
            .iter()
            .filter(|b| b.state.waiting())
            .map(|b| dir.join(format!("heard-{}", b.key)))
            .collect()
    };
    let info = system_info().await;
    let mut files = waiting(&info);
    if tx.send(Msg::System(Box::new(info))).is_err()
        || files.is_empty()
        || WATCHING.swap(true, Ordering::AcqRel)
    {
        return;
    }
    // Half an hour; opening Settings again starts anew.
    for second in 1..=1800 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        // Now and then also what changed otherwise: another browser added meanwhile, or removed.
        if second % 15 != 0 && !files.iter().any(|f| f.exists()) {
            continue;
        }
        let info = system_info().await;
        files = waiting(&info);
        if tx.send(Msg::System(Box::new(info))).is_err() || files.is_empty() {
            break;
        }
    }
    WATCHING.store(false, Ordering::Release);
}

/// The `ndm` program, without a console window of its own on Windows.
fn ndm_command() -> tokio::process::Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut c = tokio::process::Command::new(ndm_exe());
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    c
}

/// Start at login: the app's own autostart entry, and the daemon's user service
/// (`ndm daemon install`/`uninstall`; Windows has no user service, so only the entry).
async fn set_start_at_login(on: bool) -> Result<(), String> {
    let entry = tokio::task::spawn_blocking(move || crate::login::set(on))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    let args: &[&str] = if on {
        &["daemon", "install", "--no-start"]
    } else {
        &["daemon", "uninstall"]
    };
    let service = ndm_command()
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await;
    let service_ok = matches!(&service, Ok(o) if o.status.success());
    // One of the two is enough; say so only when neither worked.
    match (entry, service_ok) {
        (Err(e), false) => Err(format!("Couldn't change start at login: {e}")),
        _ => Ok(()),
    }
}

async fn system_info() -> SystemInfo {
    let links = tokio::task::spawn_blocking(|| {
        let d = ndm_link::register::status(&ndm_link::register::Env::real());
        ndm_view::LinksInput {
            supported: d.supported,
            ours: d.ours,
            current: d.magnet,
        }
    })
    .await
    .unwrap_or_default();
    let mut browsers = Vec::new();
    if let Ok(o) = ndm_command()
        .args(["native-host", "status"])
        .stdin(std::process::Stdio::null())
        .output()
        .await
    {
        for line in String::from_utf8_lossy(&o.stdout).lines() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                browsers.push(ndm_view::BrowserInput {
                    key: v["browser"].as_str().unwrap_or_default().to_owned(),
                    name: v["name"].as_str().unwrap_or_default().to_owned(),
                    detected: v["detected"].as_bool().unwrap_or(false),
                    state: ndm_view::BrowserState::from_word(
                        v["state"].as_str().unwrap_or_default(),
                    ),
                    can_add: v["browser"] != "firefox",
                    one_click: v["one_click"].as_bool().unwrap_or(false),
                    update: v["update"].as_bool().unwrap_or(false),
                    folder: v["folder"].as_str().unwrap_or_default().to_owned(),
                    page: v["page"].as_str().unwrap_or_default().to_owned(),
                    system: ndm_view::System::current(),
                });
            }
        }
    }
    SystemInfo { links, browsers }
}

async fn do_daemon_command(cmd: Cmd, client: Option<Client>, tx: UnboundedSender<Msg>) {
    let Some(client) = client else {
        let text = "Can't reach the NDM service. Retrying\u{2026}".to_owned();
        let _ = tx.send(match cmd {
            Cmd::Add { .. } | Cmd::AddOn { .. } => Msg::AddResult(Err(text)),
            Cmd::Devices(DeviceCmd::Load { .. }) => return,
            Cmd::Inspect { .. } => Msg::Preview(Err(text)),
            Cmd::InspectVideo { url } => Msg::Video {
                url,
                found: Err(text),
            },
            _ => Msg::Error(text),
        });
        return;
    };
    let fail = |e: ClientError| {
        let _ = tx.send(Msg::Error(describe(&e)));
    };
    match cmd {
        Cmd::Devices(c) => devices::run(c, &client, &tx).await,
        Cmd::AddOn {
            device,
            url,
            torrent_file,
            select,
            first,
            video,
        } => {
            let r = match source_of(&url, torrent_file.as_deref(), video) {
                Ok(source) => {
                    let mut source = source;
                    if let Source::Torrent {
                        select: s,
                        first: f,
                        ..
                    } = &mut source
                    {
                        (*s, *f) = (select, first);
                    }
                    // No folder: the other device knows where such downloads go.
                    let req = JobRequest::to_dir(source, "");
                    let r = client.submit_to(&device, &req, false).await;
                    r.map(|_| ()).map_err(|e| describe(&e))
                }
                Err(e) => Err(e),
            };
            let _ = tx.send(Msg::AddResult(r));
        }
        Cmd::Add {
            url,
            folder,
            torrent_file,
            select,
            first,
            play_early,
            together,
            schedule,
            video,
        } => {
            let r = add(
                &client,
                &url,
                &folder,
                torrent_file.as_deref(),
                Choice {
                    select,
                    first,
                    play_early,
                    together,
                    video,
                },
                schedule,
            )
            .await;
            let _ = tx.send(Msg::AddResult(r));
        }
        Cmd::InspectVideo { url } => {
            let body = ndm_proto::InspectVideoRequest {
                url: url.clone(),
                headers: Vec::new(),
                cookies: ndm_types::Cookies::default(),
            };
            let found = client.inspect_video(&body).await;
            let _ = tx.send(Msg::Video {
                url,
                found: found.map_err(|e| describe(&e)),
            });
        }
        Cmd::AutomationLoad => send_automation(&client, &tx).await,
        Cmd::UpdateSettings(p) => match client.settings().await {
            Ok(mut s) => {
                if let Some(d) = p.download_dir {
                    s.default_download_dir = d;
                }
                if let Some(n) = p.max_jobs {
                    s.max_concurrent_jobs = n;
                }
                if let Some(n) = p.connections {
                    s.default_policy.connections = n;
                }
                if let Some(v) = p.speed {
                    s.global_bytes_per_sec = v;
                }
                if let Some(v) = p.seed {
                    s.torrent.seed = v;
                }
                if let Some(v) = p.upload {
                    s.torrent.upload_limit_bps = v;
                }
                if let Some(v) = p.checks {
                    s.checks = v;
                }
                if let Some(v) = p.update_yt_dlp {
                    s.update_yt_dlp = v;
                }
                match client.set_settings(&s).await {
                    Ok(s) => {
                        let _ = tx.send(Msg::Settings(Box::new(s)));
                    }
                    Err(e) => {
                        // Put the page back to what the daemon has.
                        if let Ok(s) = client.settings().await {
                            let _ = tx.send(Msg::Settings(Box::new(s)));
                        }
                        fail(e);
                    }
                }
            }
            Err(e) => fail(e),
        },
        Cmd::Redownload { url, folder } => {
            if let Err(e) = redownload(&client, &url, &folder).await {
                let _ = tx.send(Msg::Error(e));
            }
        }
        Cmd::Verify(key) => {
            if let Ok(id) = key.parse()
                && let Err(e) = client.verify(id).await
            {
                fail(e);
            }
        }
        Cmd::ClearHistory(keys) => {
            for k in keys {
                if let Ok(id) = k.parse() {
                    let _ = client.delete_with(id, DeleteMode::ListOnly).await;
                }
            }
        }
        Cmd::LoadJobSchedule(key) => {
            if let Ok(id) = key.parse() {
                match client.get_job(id).await {
                    Ok(j) => {
                        let _ = tx.send(Msg::JobSchedule {
                            key,
                            auto: j.automation,
                        });
                    }
                    Err(e) => fail(e),
                }
            }
        }
        Cmd::SetJobSchedule { key, schedule } => {
            if let Ok(id) = key.parse()
                && let Err(e) = client.set_job_automation(id, automation_of(schedule)).await
            {
                fail(e);
            }
        }
        Cmd::EditWatch { id, new } => {
            // The daemon keeps the record of processed files by content, not by folder, so
            // removing and adding again does not process old files twice.
            if let Err(e) = client.remove_watch_folder(id).await {
                fail(e);
            } else if let Err(e) = client.add_watch_folder(new).await {
                fail(e);
            }
            send_automation(&client, &tx).await;
        }
        Cmd::LoadSystem | Cmd::MakeDefault | Cmd::NativeHost { .. } | Cmd::StartAtLogin(_) => {}
        Cmd::AddWindow(w) => {
            let days = Weekdays::parse(w.days).unwrap_or(Weekdays::ALL);
            let new = NewWindow {
                window: TimeWindow {
                    days,
                    start_min: w.start_min,
                    end_min: w.end_min,
                },
                cap_bps: w.cap_bps,
            };
            match client.add_window(new).await {
                Ok(_) => send_automation(&client, &tx).await,
                Err(e) => fail(e),
            }
        }
        Cmd::RemoveWindow(id) => match client.remove_window(id).await {
            Ok(()) => send_automation(&client, &tx).await,
            Err(e) => fail(e),
        },
        Cmd::SetDefaults {
            unmetered,
            on_power,
        } => {
            let d = ConditionDefaults {
                unmetered,
                on_power,
            };
            match client.set_condition_defaults(d).await {
                Ok(_) => send_automation(&client, &tx).await,
                Err(e) => fail(e),
            }
        }
        Cmd::AddWatch(new) => match client.add_watch_folder(new).await {
            Ok(_) => send_automation(&client, &tx).await,
            Err(e) => fail(e),
        },
        Cmd::RemoveWatch(id) => match client.remove_watch_folder(id).await {
            Ok(()) => send_automation(&client, &tx).await,
            Err(e) => fail(e),
        },
        Cmd::Inspect {
            magnet,
            torrent_file,
        } => {
            let r = inspect(
                &client,
                magnet.as_deref().unwrap_or_default(),
                torrent_file.as_deref(),
            )
            .await;
            let _ = tx.send(Msg::Preview(r));
        }
        Cmd::Play { key, file } => {
            if let Ok(id) = key.parse()
                && let Err(e) = play(&client, id, file).await
            {
                let _ = tx.send(Msg::Error(e));
            }
        }
        Cmd::PlayEarly { key, on } => {
            if let Ok(id) = key.parse()
                && let Err(e) = client.set_play_early(id, on).await
            {
                fail(e);
            }
        }
        Cmd::Helpers { key, on } => {
            let together = on.then(ndm_types::Together::default);
            if let Ok(id) = key.parse()
                && let Err(e) = client.set_helpers(id, together).await
            {
                fail(e);
            }
        }
        Cmd::SelectFiles { key, files, first } => {
            if let Ok(id) = key.parse()
                && let Err(e) = client.select_files(id, &files, Some(&first)).await
            {
                fail(e);
            }
        }
        Cmd::SetLimits { key, down, up } => {
            if let Ok(id) = key.parse()
                && let Err(e) = client.set_limits(id, down, up).await
            {
                fail(e);
            }
        }
        // Pause/resume all: jobs that cannot be paused (409) are simply skipped.
        Cmd::Pause(keys) => {
            for k in keys {
                if let Ok(id) = k.parse() {
                    let _ = client.pause(id).await;
                }
            }
        }
        Cmd::Resume(keys) => {
            for k in keys {
                if let Ok(id) = k.parse() {
                    let _ = client.resume(id).await;
                }
            }
        }
        Cmd::Cancel(k) => {
            if let Ok(id) = k.parse()
                && let Err(e) = client.cancel(id).await
            {
                fail(e);
            }
        }
        // The new result reaches the list through the daemon's job-changed event.
        Cmd::CheckAgain { key, trust_new_key } => {
            if let Ok(id) = key.parse() {
                let r = match &trust_new_key {
                    Some(k) => client.verify_trusting(id, k).await,
                    None => client.verify(id).await,
                };
                if let Err(e) = r {
                    fail(e);
                }
            }
        }
        Cmd::Delete { key, mode } => {
            if let Ok(id) = key.parse() {
                match client.delete_with(id, mode).await {
                    Ok(out) => {
                        let _ = tx.send(Msg::Deleted {
                            key,
                            trashed: out.file == FileFate::Trashed,
                            undoable: out.undoable,
                        });
                    }
                    Err(e) => fail(e),
                }
            }
        }
        Cmd::Restore(key) => {
            if let Ok(id) = key.parse()
                && let Err(e) = client.restore(id).await
            {
                fail(e);
            }
        }
        Cmd::ShutdownDaemon => {
            let _ = client.shutdown().await;
        }
        Cmd::Update(_) => {}
    }
}

/// Open a file in the person's player: the file itself once it is there, before that a link
/// that is read while the download goes on.
async fn play(client: &Client, id: ndm_types::JobId, file: Option<u32>) -> Result<(), String> {
    let link = client.play(id, file).await.map_err(|e| describe(&e))?;
    let job = client.get_job(id).await.map_err(|e| describe(&e))?;
    let ready = job.receipt.as_ref().and_then(|r| match &r.torrent {
        None => Some(r.path.clone()),
        Some(t) => t
            .files
            .iter()
            .find(|f| file.map_or(f.path.ends_with(&link.name), |i| f.index == i))
            .map(|f| (&f.disk_path).into()),
    });
    tokio::task::spawn_blocking(move || match ready.filter(|p| p.is_file()) {
        Some(path) => opener::open(path).map_err(|e| e.to_string()),
        None => ndm_link::player::play(&link.url, &link.media_type),
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The source a link or a chosen `.torrent` file stands for.
/// What a link stands for. A video in pieces is saved as the video, in the chosen
/// quality or else the usual one.
fn source_of(
    url: &str,
    torrent_file: Option<&str>,
    video: Option<ndm_view::VideoChoice>,
) -> Result<Source, String> {
    if let Some(path) = torrent_file {
        let bytes = std::fs::read(path).map_err(|e| format!("Couldn't read {path}: {e}"))?;
        Source::torrent_file(&bytes).map_err(|e| e.to_string())
    } else if url.to_ascii_lowercase().starts_with("magnet:") {
        Source::magnet(url).map_err(|e| e.to_string())
    } else if let Some(url) = ndm_types::youtube_page(url)
        .map(String::from)
        .or_else(|| ndm_view::video::is_playlist(url).then(|| url.to_owned()))
    {
        let (height, name) = video.map_or((Some(ndm_view::video::USUAL_HEIGHT), None), |v| {
            (v.height, v.name)
        });
        let mut source = Source::hls(&url, height).map_err(|e| e.to_string())?;
        if let Source::Hls { name: called, .. } = &mut source {
            *called = name;
        }
        Ok(source)
    } else {
        Source::http(url).map_err(|e| e.to_string())
    }
}

async fn inspect(
    client: &Client,
    url: &str,
    torrent_file: Option<&str>,
) -> Result<(String, Vec<ndm_view::PickFile>, bool), String> {
    let source = source_of(url, torrent_file, None)?;
    let info = client
        .inspect_torrent(&source)
        .await
        .map_err(|e| describe(&e))?;
    let files = info
        .files
        .iter()
        .map(|f| ndm_view::PickFile {
            index: f.index,
            path: f.path.clone(),
            size: f.size,
            selected: true,
            first: false,
            there: false,
        })
        .collect();
    Ok((info.name, files, info.private))
}

async fn send_automation(client: &Client, tx: &UnboundedSender<Msg>) {
    match client.automation().await {
        Ok(a) => {
            let _ = tx.send(Msg::Automation(Box::new(a)));
        }
        Err(e) => {
            let _ = tx.send(Msg::Error(describe(&e)));
        }
    }
}

/// What the add dialog's "When" section means for the daemon. A time of day is
/// the next time the clock shows it, in the computer's time zone.
fn automation_of(s: ndm_view::ScheduleRequest) -> JobAutomation {
    let start_at_ms = s.at_minutes.and_then(|m| {
        ndm_automation::next_clock_time(m, &TimeZone::system(), Timestamp::now())
            .map(Timestamp::as_millisecond)
    });
    JobAutomation {
        start_at_ms,
        window: if s.in_window {
            JobWindow::Global
        } else {
            JobWindow::None
        },
        unmetered: s.unmetered,
        on_power: s.on_power,
    }
}

/// Download a link again: a new job even though the same one is finished.
async fn redownload(client: &Client, url: &str, folder: &str) -> Result<(), String> {
    let source = source_of(url, None, None)?;
    let mut req = JobRequest::to_dir(source, folder);
    if let Ok(s) = client.settings().await {
        req.policy = s.default_policy;
    }
    client
        .submit_with(&req, true, None)
        .await
        .map(|_| ())
        .map_err(|e| describe(&e))
}

/// What was chosen in the dialog beside link and folder.
struct Choice {
    select: Option<Vec<u32>>,
    first: Vec<u32>,
    play_early: bool,
    together: bool,
    video: Option<ndm_view::VideoChoice>,
}

async fn add(
    client: &Client,
    url: &str,
    folder: &str,
    torrent_file: Option<&str>,
    choice: Choice,
    schedule: ndm_view::ScheduleRequest,
) -> Result<(), String> {
    let mut source = source_of(url, torrent_file, choice.video)?;
    if let Source::Torrent {
        select: s,
        first: f,
        ..
    } = &mut source
    {
        *s = choice.select;
        *f = choice.first;
    }
    let mut req = JobRequest::to_dir(source, folder);
    if let Ok(s) = client.settings().await {
        req.policy = s.default_policy;
    }
    req.policy.play_early |= choice.play_early;
    if choice.together {
        req.policy.together = Some(ndm_types::Together::default());
    }
    // Always explicit: unticking a default condition in the dialog must stick.
    client
        .submit_with(&req, false, Some(automation_of(schedule)))
        .await
        .map(|_| ())
        .map_err(|e| describe(&e))
}

/// Connect (starting the daemon if needed), snapshot, then stream; start over when the stream gives up.
async fn connection_loop(tx: UnboundedSender<Msg>, shared: Shared) {
    let Some(paths) = Paths::resolve(None) else {
        let _ = tx.send(Msg::Fatal("Couldn't find your home folder.".into()));
        return;
    };
    loop {
        let client = match Client::connect_upgrading(config(&paths)).await {
            Ok(c) => c,
            Err(e @ ClientError::VersionMismatch { .. }) => {
                let _ = tx.send(Msg::Fatal(e.to_string()));
                return;
            }
            Err(e) => {
                tracing::warn!("connect: {e}");
                let _ = tx.send(Msg::Input(Input::Disconnected {
                    reason: e.to_string(),
                }));
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        if let Ok(mut g) = shared.lock() {
            *g = Some(client.clone());
        }
        if let Ok(s) = client.settings().await {
            let _ = tx.send(Msg::Settings(Box::new(s)));
        }
        send_automation(&client, &tx).await;
        devices::run(DeviceCmd::Load { jobs: false }, &client, &tx).await;
        if let Err(e) = follow(&client, &tx).await {
            tracing::warn!("event stream ended: {e}");
        }
        if let Ok(mut g) = shared.lock() {
            *g = None;
        }
        let _ = tx.send(Msg::Input(Input::Disconnected {
            reason: "stream ended".into(),
        }));
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn follow(client: &Client, tx: &UnboundedSender<Msg>) -> Result<(), ClientError> {
    let list = client.list_jobs().await?;
    let _ = tx.send(Msg::Input(wire::snapshot(&list)));
    let mut stream = client.events(Some((list.epoch.clone(), list.seq)));
    loop {
        match stream.next().await? {
            StreamItem::Connected { .. } => {
                let _ = tx.send(Msg::Input(Input::Connected));
            }
            StreamItem::Event(env) => {
                if let Some(i) = wire::event(&env) {
                    let _ = tx.send(Msg::Input(i));
                }
                match &env.event {
                    ndm_client::Event::SettingsChanged { settings } => {
                        let _ = tx.send(Msg::Settings(Box::new(settings.clone())));
                    }
                    // The CLI (or another app) changed windows, conditions or folders.
                    ndm_client::Event::AutomationChanged => send_automation(client, tx).await,
                    _ => {}
                }
            }
            StreamItem::Resync { .. } => {
                let list = client.list_jobs().await?;
                let _ = tx.send(Msg::Input(wire::snapshot(&list)));
            }
            StreamItem::Disconnected { reason } => {
                let _ = tx.send(Msg::Input(Input::Disconnected { reason }));
            }
        }
    }
}
