//! The Settings page: what it says and what each field accepts. The app turns
//! the daemon's settings, its own settings and what it found out about the
//! system into a [`SettingsInput`]; this module answers with a [`SettingsVm`]
//! (words, toggles, status lines) and parses what the person typed.
//!
//! There is nothing about sharing or devices here on purpose.

use crate::format;
use crate::row::Tone;
use crate::strings::Strings;
use crate::update::{UpdateAction, UpdateState};

/// How a finished torrent is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SeedMode {
    /// Leave the swarm as soon as the download is done.
    #[default]
    Off,
    /// Keep sharing until this share ratio.
    Ratio,
    /// Keep sharing for this many minutes.
    Time,
}

/// How far the extension is in a browser (`state` of `ndm native-host status`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BrowserState {
    /// Nothing is set up.
    #[default]
    None,
    /// In place; the browser takes it at its next start.
    Restart,
    /// The person has to load it by hand.
    Steps,
    /// The browser could reach NDM, but the extension can't be added yet (Firefox).
    Helper,
    /// The extension has reached NDM.
    Connected,
}

impl BrowserState {
    /// From the word the command line prints.
    pub fn from_word(w: &str) -> Self {
        match w {
            "restart" => Self::Restart,
            "steps" => Self::Steps,
            "helper" => Self::Helper,
            "connected" => Self::Connected,
            _ => Self::None,
        }
    }

    /// Will the extension report by itself, once the person has done their part?
    pub fn waiting(self) -> bool {
        matches!(self, Self::Restart | Self::Steps)
    }
}

/// The system, for the words about its own windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    /// Linux and the like.
    Linux,
    /// macOS.
    Mac,
    /// Windows.
    Windows,
}

impl System {
    /// The one this program was built for.
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Linux
        }
    }
}

/// A browser the extension can be added to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserInput {
    /// Value for `ndm native-host install --browser`.
    pub key: String,
    /// "Chrome".
    pub name: String,
    /// The browser has been used on this computer.
    pub detected: bool,
    /// How far the extension is.
    pub state: BrowserState,
    /// The browser would keep it (Firefox: not before Mozilla has signed it).
    pub can_add: bool,
    /// NDM can add it without steps by hand; the system asks for the password.
    pub one_click: bool,
    /// NDM carries a newer one than the browser has, and can put it there.
    pub update: bool,
    /// The folder to load it from.
    pub folder: String,
    /// Address of the browser's page about extensions.
    pub page: String,
    /// Whose windows the steps speak of.
    pub system: System,
}

/// What the system opens links and torrent files with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinksInput {
    /// This system lets the app set it (false on macOS).
    pub supported: bool,
    /// NDM is the one for all three.
    pub ours: bool,
    /// The program now opening `magnet:` links, if known.
    pub current: Option<String>,
}

/// What the updater says, for the Updates section. `None` in [`SettingsInput::updates`]
/// means this build has no update key (updates are off, fail-closed).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdatesInput {
    /// "Check for updates automatically".
    pub auto: bool,
    /// `stable` or `beta`.
    pub channel: String,
    /// Where the updater is now.
    pub state: UpdateState,
}

/// What the Settings page needs to know.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsInput {
    /// Default download folder (None: the system's Downloads folder).
    pub download_dir: Option<String>,
    /// The system's Downloads folder, shown when none is set.
    pub system_download_dir: String,
    /// Downloads at the same time.
    pub max_jobs: u32,
    /// Connections per download.
    pub connections: u32,
    /// Global speed limit, bytes per second.
    pub speed_bps: Option<u64>,
    /// Torrent seeding: share ratio in percent.
    pub seed_ratio_percent: Option<u32>,
    /// Torrent seeding: minutes.
    pub seed_minutes: Option<u32>,
    /// Torrent upload limit, bytes per second.
    pub upload_bps: Option<u32>,
    /// NDM starts when the person signs in.
    pub start_at_login: bool,
    /// Show the tray icon.
    pub show_tray: bool,
    /// Start with the window hidden.
    pub start_hidden: bool,
    /// Links open the add dialog first.
    pub ask_before_adding: bool,
    /// Link handlers.
    pub links: LinksInput,
    /// File checks: read the site's signed file list after a download.
    pub check_site_manifest: bool,
    /// File checks: look for published checksum files.
    pub check_checksum_files: bool,
    /// Compute checksums of every download.
    pub compute_hashes: bool,
    /// Keep `yt-dlp` up to date (None: no YouTube here).
    pub update_yt_dlp: Option<bool>,
    /// The updater (None: not set up in this build).
    pub updates: Option<UpdatesInput>,
    /// Browsers (empty while still looking).
    pub browsers: Vec<BrowserInput>,
    /// "0.0.1".
    pub version: String,
    /// The folder with NDM's database and settings.
    pub data_dir: String,
}

/// A switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToggleVm {
    /// Stable id.
    pub id: &'static str,
    /// What it says.
    pub label: String,
    /// One line under it, when there is something to explain.
    pub help: Option<String>,
    /// Current value.
    pub on: bool,
    /// Can be changed now.
    pub enabled: bool,
}

/// One browser line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserRowVm {
    /// For the install command.
    pub key: String,
    /// "Chrome".
    pub name: String,
    /// How it stands, or what to do next.
    pub status: String,
    /// Something is set up: the button takes it away.
    pub added: bool,
    /// "Add to Chrome" or "Remove"; none where it can't be added yet.
    pub button: Option<String>,
    /// "Update", when there is a newer one.
    pub update: Option<String>,
    /// What to do by hand.
    pub steps: Option<StepsVm>,
}

/// Loading the extension by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepsVm {
    /// The steps, in order.
    pub lines: Vec<String>,
    /// The address to copy, and the button for it.
    pub page: String,
    /// "Copy the address".
    pub copy_page: String,
    /// The folder to choose.
    pub folder: String,
    /// "Copy the folder's path".
    pub copy_folder: String,
    /// "Show the folder".
    pub show_folder: String,
}

/// The settings page, in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsVm {
    /// "Settings".
    pub title: String,
    /// General section title.
    pub general_title: String,
    /// The four switches of General.
    pub general: Vec<ToggleVm>,
    /// Downloads section title.
    pub downloads_title: String,
    /// "Save in".
    pub folder_label: String,
    /// The folder, or the system's.
    pub folder_value: String,
    /// "Choose folder".
    pub folder_button: String,
    /// "Downloads at the same time".
    pub max_label: String,
    /// "Connections per download".
    pub connections_label: String,
    /// "Speed limit, MB/s".
    pub speed_label: String,
    /// Under the speed field.
    pub speed_help: String,
    /// Field texts as they should start.
    pub max_text: String,
    /// Connections field.
    pub connections_text: String,
    /// Speed field ("" = no limit).
    pub speed_text: String,
    /// File-check switches of Downloads: "Check site signatures" and
    /// "Check published checksum files" (ids `check-site`, `check-sums`), and on the
    /// computer that of `yt-dlp` (`yt-dlp`).
    pub checks: Vec<ToggleVm>,
    /// Torrents section title.
    pub torrents_title: String,
    /// The explanation of seeding.
    pub seed_help: String,
    /// Seeding mode now.
    pub seed_mode: SeedMode,
    /// Labels of the three modes, in [`SeedMode`] order.
    pub seed_labels: [String; 3],
    /// Ratio ("1.5") or minutes ("90") as text.
    pub seed_value_text: String,
    /// Label of the value field for the current mode.
    pub seed_value_label: String,
    /// "Upload limit, MB/s".
    pub upload_label: String,
    /// Upload field.
    pub upload_text: String,
    /// "NDM uses a random port..."
    pub port_note: String,
    /// Automation title.
    pub automation_title: String,
    /// Where to find it.
    pub automation_text: String,
    /// "Open Automation".
    pub automation_button: String,
    /// Browser extension title.
    pub browser_title: String,
    /// What the extension does and what installing changes.
    pub browser_help: String,
    /// One line per browser.
    pub browsers: Vec<BrowserRowVm>,
    /// Shown while the browsers are being looked up.
    pub browsers_loading: Option<String>,
    /// Links title.
    pub links_title: String,
    /// What the handlers are for.
    pub links_help: String,
    /// "NDM opens magnet links and .torrent files" or who does.
    pub links_status: String,
    /// "Make NDM the default for magnet links and .torrent files".
    pub links_button: String,
    /// The button does something.
    pub links_button_enabled: bool,
    /// Updates section.
    pub updates: UpdatesVm,
    /// About section.
    pub about: AboutVm,
}

/// One choice of the release channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelVm {
    /// `stable` or `beta`, as `UpdateCmd::SetChannel` takes it.
    pub id: &'static str,
    /// What it says.
    pub label: String,
    /// This is the current one.
    pub selected: bool,
}

/// The Updates section. When this build has no update key, `set_up` is false: only
/// `status` ("Updates aren't set up in this build of NDM.") is shown, no controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdatesVm {
    /// "Updates".
    pub title: String,
    /// The updater's sentence.
    pub status: String,
    /// Its colour.
    pub tone: Tone,
    /// There are controls to show.
    pub set_up: bool,
    /// "Check for updates automatically" (id `update-auto`).
    pub auto: Option<ToggleVm>,
    /// "Release channel".
    pub channel_label: String,
    /// Stable and Beta.
    pub channels: Vec<ChannelVm>,
    /// "Check now".
    pub check_label: String,
    /// A check can be started now (none is running and nothing is being installed).
    pub check_enabled: bool,
    /// "Download and install" / "Restart to update", when the state asks for it.
    pub action: Option<(UpdateAction, String)>,
}

/// About.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AboutVm {
    /// "About".
    pub title: String,
    /// "NDM 0.0.1".
    pub version_line: String,
    /// Link text.
    pub licences_label: String,
    /// NDM's own licence, by its short name.
    pub licence: String,
    /// "Data folder".
    pub data_label: String,
    /// The folder.
    pub data_dir: String,
    /// "Open folder".
    pub data_button: String,
}

fn toggle(s: &Strings, id: &'static str, on: bool, enabled: bool, help: bool) -> ToggleVm {
    ToggleVm {
        id,
        label: s.t(&format!("settings-{id}")),
        help: help.then(|| s.t(&format!("settings-{id}-help"))),
        on,
        enabled,
    }
}

/// "12.5" for 12 500 000 B/s; empty when there is no limit.
fn mb_text(bps: Option<u64>) -> String {
    bps.map_or_else(String::new, |b| {
        let mb = b as f64 / 1_000_000.0;
        let t = format!("{mb:.2}");
        t.trim_end_matches('0').trim_end_matches('.').to_owned()
    })
}

fn browser_row(s: &Strings, b: &BrowserInput) -> BrowserRowVm {
    let named = |id: &str| s.f(id, &[("browser", b.name.as_str().into())]);
    let added = b.state != BrowserState::None;
    let status = match b.state {
        BrowserState::Connected => s.t("settings-browser-connected"),
        BrowserState::Restart => named("settings-browser-restart"),
        BrowserState::Steps => named("settings-browser-by-hand"),
        BrowserState::Helper => named("settings-browser-helper"),
        BrowserState::None if !b.detected => s.t("settings-browser-not-found"),
        BrowserState::None if !b.can_add => named("settings-browser-helper"),
        BrowserState::None if b.one_click => s.t("settings-browser-password"),
        BrowserState::None => s.t("settings-browser-not-added"),
    };
    let steps = (b.state == BrowserState::Steps).then(|| StepsVm {
        lines: vec![
            named("settings-browser-step-page"),
            s.t("settings-browser-step-developer"),
            s.t(match b.system {
                System::Linux => "settings-browser-step-load-linux",
                System::Mac => "settings-browser-step-load-mac",
                System::Windows => "settings-browser-step-load-windows",
            }),
        ],
        page: b.page.clone(),
        copy_page: s.t("settings-browser-copy-page"),
        folder: b.folder.clone(),
        copy_folder: s.t("settings-browser-copy-folder"),
        show_folder: s.t("settings-browser-show-folder"),
    });
    BrowserRowVm {
        key: b.key.clone(),
        name: b.name.clone(),
        status,
        added,
        button: if added {
            Some(s.t("settings-browser-remove"))
        } else {
            b.can_add.then(|| named("settings-browser-add"))
        },
        update: b.update.then(|| s.t("settings-browser-update")),
        steps,
    }
}

impl SettingsInput {
    fn updates_vm(&self, s: &Strings) -> UpdatesVm {
        let title = s.t("settings-updates");
        let Some(u) = &self.updates else {
            return UpdatesVm {
                title,
                status: s.t("update-failed-not-configured"),
                tone: Tone::Muted,
                set_up: false,
                auto: None,
                channel_label: String::new(),
                channels: Vec::new(),
                check_label: String::new(),
                check_enabled: false,
                action: None,
            };
        };
        let vm = u.state.view(s);
        let busy = matches!(
            u.state,
            UpdateState::Checking
                | UpdateState::Downloading { .. }
                | UpdateState::InstallerStarted { .. }
        );
        UpdatesVm {
            title,
            status: vm.text,
            tone: vm.tone,
            set_up: true,
            auto: Some(ToggleVm {
                id: "update-auto",
                label: s.t("update-auto"),
                help: Some(s.t("update-auto-help")),
                on: u.auto,
                enabled: true,
            }),
            channel_label: s.t("update-channel"),
            channels: [
                ("stable", "update-channel-stable"),
                ("beta", "update-channel-beta"),
            ]
            .into_iter()
            .map(|(id, label)| ChannelVm {
                id,
                label: s.t(label),
                selected: u.channel == id,
            })
            .collect(),
            check_label: s.t("settings-updates-check-now"),
            check_enabled: !busy,
            action: vm
                .action
                .filter(|(a, _)| matches!(a, UpdateAction::Install | UpdateAction::Restart)),
        }
    }

    /// Everything the page shows.
    pub fn view(&self, s: &Strings) -> SettingsVm {
        let seed_mode = if self.seed_ratio_percent.is_some() {
            SeedMode::Ratio
        } else if self.seed_minutes.is_some() {
            SeedMode::Time
        } else {
            SeedMode::Off
        };
        let seed_value_text = match seed_mode {
            SeedMode::Ratio => {
                let r = f64::from(self.seed_ratio_percent.unwrap_or(0)) / 100.0;
                let t = format!("{r:.2}");
                t.trim_end_matches('0').trim_end_matches('.').to_owned()
            }
            SeedMode::Time => self.seed_minutes.unwrap_or(0).to_string(),
            SeedMode::Off => String::new(),
        };
        let seed_value_label = match seed_mode {
            SeedMode::Ratio => s.t("settings-seed-ratio-value"),
            SeedMode::Time => s.t("settings-seed-time-value"),
            SeedMode::Off => String::new(),
        };
        let links_status = if !self.links.supported {
            s.t("settings-links-status-mac")
        } else if self.links.ours {
            s.t("settings-links-status-ours")
        } else if let Some(c) = &self.links.current {
            s.f("settings-links-status-other", &[("app", c.as_str().into())])
        } else {
            s.t("settings-links-status-none")
        };
        let browsers = self.browsers.iter().map(|b| browser_row(s, b)).collect();
        SettingsVm {
            title: s.t("settings-title"),
            general_title: s.t("settings-general"),
            general: vec![
                toggle(s, "login", self.start_at_login, true, true),
                toggle(s, "tray", self.show_tray, true, true),
                toggle(s, "hidden", self.start_hidden, self.show_tray, true),
                toggle(s, "ask", self.ask_before_adding, true, true),
            ],
            downloads_title: s.t("settings-downloads"),
            folder_label: s.t("settings-folder"),
            folder_value: self
                .download_dir
                .clone()
                .unwrap_or_else(|| self.system_download_dir.clone()),
            folder_button: s.t("settings-folder-choose"),
            max_label: s.t("settings-max-jobs"),
            connections_label: s.t("settings-connections"),
            speed_label: s.t("settings-speed"),
            speed_help: s.t("settings-speed-help"),
            max_text: self.max_jobs.to_string(),
            connections_text: self.connections.to_string(),
            speed_text: mb_text(self.speed_bps),
            checks: vec![
                toggle(s, "check-site", self.check_site_manifest, true, true),
                toggle(s, "check-sums", self.check_checksum_files, true, true),
                toggle(s, "check-hash", self.compute_hashes, true, true),
            ]
            .into_iter()
            .chain(
                self.update_yt_dlp
                    .map(|on| toggle(s, "yt-dlp", on, true, true)),
            )
            .collect(),
            torrents_title: s.t("settings-torrents"),
            seed_help: s.t("settings-seed-help"),
            seed_mode,
            seed_labels: [
                s.t("settings-seed-off"),
                s.t("settings-seed-ratio"),
                s.t("settings-seed-time"),
            ],
            seed_value_text,
            seed_value_label,
            upload_label: s.t("settings-upload"),
            upload_text: mb_text(self.upload_bps.map(u64::from)),
            port_note: s.t("settings-port-note"),
            automation_title: s.t("settings-automation"),
            automation_text: s.t("settings-automation-text"),
            automation_button: s.t("settings-automation-open"),
            browser_title: s.t("settings-browser"),
            browser_help: s.t("settings-browser-help"),
            browsers_loading: self
                .browsers
                .is_empty()
                .then(|| s.t("settings-browser-loading")),
            browsers,
            links_title: s.t("settings-links"),
            links_help: s.t("settings-links-help"),
            links_status,
            links_button: s.t("settings-links-button"),
            links_button_enabled: self.links.supported && !self.links.ours,
            updates: self.updates_vm(s),
            about: AboutVm {
                title: s.t("settings-about"),
                version_line: s.f(
                    "settings-about-version",
                    &[("version", self.version.as_str().into())],
                ),
                licences_label: s.t("settings-about-licences"),
                licence: "GPL-3.0".to_owned(),
                data_label: s.t("settings-about-data"),
                data_dir: self.data_dir.clone(),
                data_button: s.t("settings-about-data-open"),
            },
        }
    }
}

// ---- what the person types ------------------------------------------------

fn number(text: &str) -> Option<f64> {
    let t = text.trim().replace(',', ".");
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Downloads at the same time: 1 to 64.
pub fn parse_max_jobs(text: &str, s: &Strings) -> Result<u32, String> {
    match text.trim().parse::<u32>() {
        Ok(n) if (1..=64).contains(&n) => Ok(n),
        _ => Err(s.t("settings-error-max-jobs")),
    }
}

/// Connections per download: 1 to 32.
pub fn parse_connections(text: &str, s: &Strings) -> Result<u32, String> {
    match text.trim().parse::<u32>() {
        Ok(n) if (1..=32).contains(&n) => Ok(n),
        _ => Err(s.t("settings-error-connections")),
    }
}

/// A speed in megabytes per second ("1.5"); empty means no limit. `min_bps` is the
/// smallest the daemon accepts (torrent limits: 16 384).
pub fn parse_speed_mb(text: &str, min_bps: u64, s: &Strings) -> Result<Option<u64>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    match number(text) {
        Some(mb) if mb > 0.0 && mb < 100_000.0 => {
            let bps = (mb * 1_000_000.0) as u64;
            if bps < min_bps {
                Err(s.f(
                    "settings-error-speed-min",
                    &[("min", format::speed(min_bps).into())],
                ))
            } else {
                Ok(Some(bps))
            }
        }
        _ => Err(s.t("settings-error-speed")),
    }
}

/// A share ratio ("1.5") as percent.
pub fn parse_ratio_percent(text: &str, s: &Strings) -> Result<u32, String> {
    match number(text) {
        Some(r) if r > 0.0 && r <= 1000.0 => Ok(((r * 100.0).round() as u32).max(1)),
        _ => Err(s.t("settings-error-ratio")),
    }
}

/// Minutes of seeding (at least 1).
pub fn parse_minutes(text: &str, s: &Strings) -> Result<u32, String> {
    match text.trim().parse::<u32>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => Err(s.t("settings-error-minutes")),
    }
}
