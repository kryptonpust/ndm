//! `ndm devices`, and what other commands do with `--device`: the person's other devices.

use std::io::{BufRead as _, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use ndm_client::{
    Client, ClientError, DeviceSettings, FetchState, JobAction, JoinDevices, PairingState,
    PairingView, Paths, Role, StartPairing, UpdateDevice,
};
use ndm_proto::LOW_BATTERY_PERCENT;
use ndm_types::{Destination, JobRequest, JobState};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::progress::{self, Line, human_bytes};
use crate::{Cli, GetArgs, absolute, automation::parse_size, remote, short};

#[derive(Subcommand)]
pub enum DevicesCmd {
    /// List your devices and whether they answer (the default).
    List,
    /// Let another device in: shows a code to give to `ndm devices join` over there.
    Pair {
        /// What it may do: `member` starts downloads on your other devices and gets their
        /// files, `admin` also manages devices, `receive-only` only takes downloads.
        #[arg(long, default_value = "member")]
        role: Role,
        /// Name of this device, when it is the first of the group.
        #[arg(long)]
        name: Option<String>,
    },
    /// Join the devices of the one that shows this code.
    Join {
        /// The code from `ndm devices pair`. `-` reads it from the standard input, so that
        /// it does not show up in the list of processes.
        code: String,
        /// Name of this device.
        #[arg(long)]
        name: Option<String>,
    },
    /// Give a device another name.
    Rename {
        /// Name or id.
        device: String,
        /// New name.
        name: String,
    },
    /// Change what a device may do.
    Role {
        /// Name or id.
        device: String,
        /// `admin`, `member` or `receive-only`.
        role: Role,
    },
    /// Take a device out, for good (lost, stolen, sold). To use it again, run
    /// `ndm devices leave` on it and pair it anew.
    Remove {
        /// Name or id.
        device: String,
    },
    /// Take this device out and forget the others.
    Leave,
    /// Show what other devices did, or tried to do, here.
    Log,
    /// Show or change what other devices may do here.
    Settings(SettingsArgs),
}

#[derive(Args)]
pub struct SettingsArgs {
    /// Let other devices start downloads here: `on` or `off`.
    #[arg(long, value_parser = ["on", "off"])]
    accept: Option<String>,
    /// Folder for downloads that other devices start.
    #[arg(long, value_name = "DIR")]
    folder: Option<PathBuf>,
    /// Largest download another device may start here, e.g. `50G`, or `off` for any size.
    #[arg(long, value_name = "SIZE")]
    max_size: Option<String>,
    /// Address of an iroh relay (`https://...`) to use when devices cannot reach each other
    /// directly, or `off`. Set the same on all devices.
    #[arg(long, value_name = "URL")]
    relay: Option<String>,
    /// Help other devices with their downloads (`ndm get --all-devices` over there): `on`,
    /// `off`, or `always`, also when the battery is low and on a metered connection.
    /// Plain `on` helps on battery until it is low.
    #[arg(long, value_parser = ["on", "off", "always"])]
    assist: Option<String>,
    /// Name of this device's internet connection, if NDM gets it wrong: devices with the
    /// same name share one line. `auto`: find out.
    #[arg(long, value_name = "NAME")]
    line: Option<String>,
}

/// `text` without what would steer the terminal or reorder what is read: control characters
/// and the marks that change the direction of writing. Other devices choose names, messages
/// and file names.
pub(crate) fn plain(text: &str) -> String {
    let odd =
        |c: char| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    text.chars()
        .map(|c| if odd(c) { '\u{fffd}' } else { c })
        .collect()
}

/// [`plain`] for every text in `v`.
pub(crate) fn clean<T: Serialize + DeserializeOwned>(v: &T) -> Result<T> {
    fn walk(v: &mut Value) {
        match v {
            Value::String(s) => *s = plain(s),
            Value::Array(a) => a.iter_mut().for_each(walk),
            Value::Object(o) => o.values_mut().for_each(walk),
            _ => {}
        }
    }
    let mut json = serde_json::to_value(v)?;
    walk(&mut json);
    Ok(serde_json::from_value(json)?)
}

/// An error that may repeat what another device said.
pub(crate) fn plain_error(e: ClientError) -> anyhow::Error {
    let text = e.to_string();
    let safe = plain(&text);
    if safe == text {
        e.into()
    } else {
        anyhow::anyhow!(safe)
    }
}

/// An answer that may carry text of another device.
pub(crate) fn said<T: Serialize + DeserializeOwned>(r: Result<T, ClientError>) -> Result<T> {
    clean(&r.map_err(plain_error)?)
}

pub async fn run(cli: &Cli, paths: &Paths, cmd: Option<&DevicesCmd>) -> Result<ExitCode> {
    let client = remote::connect(cli, paths).await?;
    match cmd.unwrap_or(&DevicesCmd::List) {
        DevicesCmd::List => list(&client).await?,
        DevicesCmd::Pair { role, name } => return pair(&client, *role, name.clone()).await,
        DevicesCmd::Join { code, name } => return join(&client, code, name.clone()).await,
        DevicesCmd::Rename { device, name } => {
            let d = said(client.find_device(device).await)?;
            let change = UpdateDevice {
                name: Some(name.clone()),
                role: None,
            };
            said(client.update_device(&d.id, &change).await)?;
            println!("{} is now called {name}", d.name);
        }
        DevicesCmd::Role { device, role } => {
            let d = said(client.find_device(device).await)?;
            let change = UpdateDevice {
                name: None,
                role: Some(*role),
            };
            said(client.update_device(&d.id, &change).await)?;
            println!("{} is now {role}", d.name);
        }
        DevicesCmd::Remove { device } => {
            let d = said(client.find_device(device).await)?;
            if d.this {
                bail!(
                    "{} is this device; `ndm devices leave` takes it out",
                    d.name
                );
            }
            said(client.remove_device(&d.id).await)?;
            println!(
                "removed {}; your other devices refuse it once they hear of it",
                d.name
            );
        }
        DevicesCmd::Leave => {
            said(client.leave_devices().await)?;
            println!("this device is on its own again");
        }
        DevicesCmd::Log => {
            for e in said(client.device_log(100).await)? {
                let job = e
                    .job_id
                    .map_or_else(String::new, |j| format!("  {}", &j[..8]));
                println!(
                    "{}  {:<16}  {:<9}  {:<7}{job}  {}",
                    crate::automation::local_time(e.at_ms),
                    e.device,
                    e.action,
                    if e.allowed { "ok" } else { "refused" },
                    e.detail
                );
            }
        }
        DevicesCmd::Settings(args) => settings(&client, args).await?,
    }
    Ok(ExitCode::SUCCESS)
}

async fn list(client: &Client) -> Result<()> {
    let l = said(client.devices(true).await)?;
    if l.removed {
        println!(
            "this device was taken out of the group by another one; `ndm devices leave` forgets the group"
        );
        return Ok(());
    }
    if l.devices.len() < 2 {
        println!("no other device yet; `ndm devices pair` lets one in");
        return Ok(());
    }
    println!(
        "{:<11}  {:<20}  {:<12}  {:<7}  FREE",
        "ID", "NAME", "ROLE", "STATE"
    );
    for d in l.devices {
        let state = match (d.this, d.online) {
            (true, _) => "this",
            (_, true) => "online",
            _ => "offline",
        };
        let caps = d.capabilities.unwrap_or_default();
        let free = caps.free_bytes.map_or_else(|| "?".into(), human_bytes);
        println!(
            "{:<11}  {:<20}  {:<12}  {state:<7}  {free}",
            &d.id[..11],
            d.name,
            d.role
        );
    }
    Ok(())
}

/// Follow the pairing until it is in one of these states. Ctrl-C gives it up.
async fn until(client: &Client, states: &[PairingState]) -> Result<PairingView> {
    loop {
        let v = said(client.pairing().await)?;
        if states.contains(&v.state) {
            return Ok(v);
        }
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(200)) => {}
            _ = tokio::signal::ctrl_c() => {
                client.stop_pairing().await?;
                bail!("given up");
            }
        }
    }
}

fn failed(v: &PairingView) -> anyhow::Error {
    let why = v.error.as_deref().unwrap_or("it did not work");
    anyhow::anyhow!("not paired: {why}")
}

use PairingState::{Confirm, Done, Failed};

async fn pair(client: &Client, role: Role, name: Option<String>) -> Result<ExitCode> {
    let how = StartPairing {
        role: Some(role),
        name,
    };
    let v = said(client.start_pairing(&how).await)?;
    println!("On the other device, run within two minutes:\n");
    println!("  ndm devices join {}\n", v.code.unwrap_or_default());
    println!("The code lets one device ask to join. Do not show it to anyone else.");
    std::io::stdout().flush()?;
    let v = until(client, &[Confirm, Done, Failed]).await?;
    if v.state == Failed {
        return Err(failed(&v));
    }
    let digits = v.confirmation.clone().unwrap_or_default();
    println!(
        "\n{} wants to join. It must show:  {digits}",
        v.peer.as_deref().unwrap_or("A device")
    );
    let yes = ask("Does it show the same digits? [y/N] ").await?;
    said(client.answer_pairing(yes).await)?;
    let v = until(client, &[Done, Failed]).await?;
    if v.state == Failed {
        return Err(failed(&v));
    }
    println!("paired with {} ({role})", v.peer.unwrap_or_default());
    Ok(ExitCode::SUCCESS)
}

async fn ask(question: &str) -> Result<bool> {
    print!("{question}");
    std::io::stdout().flush()?;
    let line = tokio::task::spawn_blocking(|| {
        let mut s = String::new();
        std::io::stdin().lock().read_line(&mut s).map(|_| s)
    })
    .await??;
    Ok(matches!(line.trim().to_lowercase().as_str(), "y" | "yes"))
}

async fn join(client: &Client, code: &str, name: Option<String>) -> Result<ExitCode> {
    let code = if code == "-" {
        std::io::stdin()
            .lock()
            .lines()
            .next()
            .context("no code on the standard input")??
    } else {
        code.to_owned()
    };
    said(client.join_devices(&JoinDevices { code, name }).await)?;
    let v = until(client, &[Confirm, Done, Failed]).await?;
    if v.state == Failed {
        return Err(failed(&v));
    }
    println!(
        "Compare with {}:  {}",
        v.peer.as_deref().unwrap_or("the other device"),
        v.confirmation.as_deref().unwrap_or_default()
    );
    println!("Say yes over there if it shows the same digits. Waiting ...");
    std::io::stdout().flush()?;
    let v = until(client, &[Done, Failed]).await?;
    if v.state == Failed {
        return Err(failed(&v));
    }
    println!("paired with {}", v.peer.unwrap_or_default());
    Ok(ExitCode::SUCCESS)
}

async fn settings(client: &Client, args: &SettingsArgs) -> Result<()> {
    let mut s = client.device_settings().await?;
    let old = s.clone();
    if let Some(a) = &args.accept {
        s.accept_jobs = a == "on";
    }
    if let Some(f) = &args.folder {
        let f = absolute(f)?;
        s.folder = Some(
            f.to_str()
                .context("the folder's name is not text")?
                .to_owned(),
        );
    }
    match args.max_size.as_deref() {
        None => {}
        Some("off") => s.max_file_bytes = None,
        Some(size) => s.max_file_bytes = Some(parse_size(size)?),
    }
    match args.relay.as_deref() {
        None => {}
        Some("off") => s.relay_url = None,
        Some(url) => s.relay_url = Some(url.to_owned()),
    }
    if let Some(a) = args.assist.as_deref() {
        s.help = a != "off";
        s.help_on_battery = a == "always";
        s.help_on_metered = a == "always";
    }
    match args.line.as_deref() {
        None => {}
        Some("auto") => s.line = None,
        Some(name) => s.line = Some(name.to_owned()),
    }
    if s != old {
        s = client.set_device_settings(&s).await?;
    }
    let DeviceSettings {
        accept_jobs,
        folder,
        max_file_bytes,
        relay_url,
        help,
        help_on_battery,
        help_on_metered,
        line,
    } = s;
    let or = |v: Option<String>, none: &str| v.unwrap_or_else(|| none.to_owned());
    println!("accept   {}", if accept_jobs { "on" } else { "off" });
    println!("folder   {}", or(folder, "the default download folder"));
    println!("size     {}", or(max_file_bytes.map(human_bytes), "any"));
    println!("relay    {}", or(relay_url, "none"));
    let low = format!("below {LOW_BATTERY_PERCENT}% battery while not charging");
    let when = match (help, help_on_battery, help_on_metered) {
        (false, ..) => "off".to_owned(),
        (_, false, false) => format!("on (not on a metered connection or {low})"),
        (_, true, false) => "on (not on a metered connection)".to_owned(),
        (_, false, true) => format!("on (not {low})"),
        (_, true, true) => "always".to_owned(),
    };
    println!("assist   {when}");
    println!("line     {}", or(line, "found out by itself"));
    Ok(())
}

// ------------------------------------------------------ downloads over there

/// Where `-o` points on another device: a folder below its download folder.
pub fn subfolder(args: &GetArgs) -> Result<PathBuf> {
    if args.output == std::path::Path::new(".") {
        return Ok(PathBuf::new());
    }
    if args.output.is_absolute() {
        bail!(
            "with --device, -o names a subfolder of the other device's download folder, like `-o models`"
        );
    }
    Ok(args.output.clone())
}

/// `ndm get --device`: start these downloads over there and follow them.
pub async fn get(
    client: &Client,
    name: &str,
    args: &GetArgs,
    reqs: &[JobRequest],
) -> Result<ExitCode> {
    if crate::automation::from_get(args)?.is_some() || args.cache_only {
        bail!(
            "--at, --in-window, --unmetered, --on-power and --cache-only do not work with --device yet"
        );
    }
    let d = said(client.find_device(name).await)?;
    let mut ids = Vec::new();
    for r in reqs {
        let mut job = said(client.submit_to(&d.id, r, args.force).await)?.job;
        if matches!(job.state, JobState::Paused) {
            job = said(client.control_on(&d.id, job.id, JobAction::Resume).await)?;
        }
        if args.no_wait {
            println!("{}", job.id);
        }
        ids.push(job.id);
    }
    if args.no_wait {
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!(
        "downloading on {}; Ctrl-C stops watching, not the download",
        d.name
    );
    remote::follow_on(client, &ids, Some(&d)).await
}

/// The request for another device: the same, saved into a subfolder over there.
pub fn relocated(mut req: JobRequest, args: &GetArgs) -> Result<JobRequest> {
    req.dest = Destination::Dir {
        path: subfolder(args)?,
    };
    Ok(req)
}

/// `ndm pause`, `resume` and `cancel` with `--device`.
pub async fn control(client: &Client, name: &str, id: &str, action: JobAction) -> Result<ExitCode> {
    let d = said(client.find_device(name).await)?;
    let job = said(client.find_device_job(&d.id, id).await)?;
    let v = said(client.control_on(&d.id, job.id, action).await)?;
    println!("{}  {} on {}", short(v.id), v.state.tag(), d.name);
    Ok(ExitCode::SUCCESS)
}

/// `ndm list --all-devices`.
pub async fn list_all(client: &Client) -> Result<ExitCode> {
    let all = said(client.all_device_jobs().await)?;
    let width = all.iter().map(|d| d.name.chars().count()).max();
    let width = width.unwrap_or(6).clamp(6, 24);
    let mut code = ExitCode::SUCCESS;
    println!(
        "{:<width$}  {:<8}  {:<13}  {:>10}  TARGET",
        "DEVICE", "ID", "STATE", "SIZE"
    );
    for d in &all {
        for row in remote::rows(&d.jobs) {
            println!("{:<width$}  {row}", d.name);
        }
        if let Some(e) = &d.error {
            eprintln!("{}: {e}", d.name);
            code = ExitCode::FAILURE;
        }
    }
    Ok(code)
}

/// `ndm fetch`.
pub async fn fetch(
    client: &Client,
    id: &str,
    from: &str,
    output: &std::path::Path,
) -> Result<ExitCode> {
    let d = said(client.find_device(from).await)?;
    let job = said(client.find_device_job(&d.id, id).await)?;
    let dir = absolute(output)?;
    let dir = dir.to_str().context("the folder's name is not text")?;
    let mut v = said(client.fetch_from(&d.id, job.id, dir).await)?;
    let mut last = v.bytes_done;
    let mut speed = 0.0;
    let step = Duration::from_millis(250);
    loop {
        match v.state {
            FetchState::Done => {
                eprint!("\r\x1b[2K");
                println!("{}", v.path.as_deref().unwrap_or_default());
                println!("size   {}", human_bytes(v.size.unwrap_or(v.bytes_done)));
                if v.resumed_from > 0 {
                    println!("{} were here already", human_bytes(v.resumed_from));
                }
                println!("blake3 {}", v.blake3.unwrap_or_default());
                println!("identical to the file on {}", d.name);
                return Ok(ExitCode::SUCCESS);
            }
            FetchState::Failed => {
                eprint!("\r\x1b[2K");
                bail!("{}", v.error.as_deref().unwrap_or("the copy failed"));
            }
            FetchState::Stopped => bail!("stopped"),
            FetchState::Connecting | FetchState::Transferring => {}
        }
        let line = Line {
            filename: &v.name,
            bytes_done: v.bytes_done,
            total: v.size,
            phase: match v.state {
                FetchState::Transferring => "transferring",
                _ => "connecting",
            },
        };
        eprint!("\r\x1b[2K{}", progress::render(&line, speed));
        let _ = std::io::stderr().flush();
        tokio::select! {
            () = tokio::time::sleep(step) => {}
            _ = tokio::signal::ctrl_c() => {
                client.stop_fetch(&v.id).await?;
                eprintln!("\nstopped; the same command continues it");
                return Ok(ExitCode::from(130));
            }
        }
        v = said(client.fetch_state(&v.id).await)?;
        let now = v.bytes_done.saturating_sub(last) as f64 / step.as_secs_f64();
        speed = speed * 0.7 + now * 0.3;
        last = v.bytes_done;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_devices_text_cannot_steer_the_terminal() {
        assert_eq!(
            plain("a\u{1b}[2J\rb\u{202e}c\u{2066}d\u{9b} ö"),
            "a\u{fffd}[2J\u{fffd}b\u{fffd}c\u{fffd}d\u{fffd} ö"
        );
        let id = ndm_types::JobId::new();
        let request = JobRequest::http_to_dir("https://example.org/f", "/tmp").expect("request");
        let view: ndm_client::JobView = serde_json::from_value(serde_json::json!({
            "id": id, "state": {"state": "queued"}, "request": request, "receipt": null,
            "resolved": null, "created_at_ms": 0, "updated_at_ms": 0,
            "progress": {"job_id": id, "bytes_done": 0, "total": null, "phase": "\u{1b}]0;x",
                         "speed_bps": 0, "filename": "evil\u{202e}gpj.exe"},
        }))
        .expect("view");
        let view = clean(&view).expect("clean");
        assert_eq!(view.progress.filename, "evil\u{fffd}gpj.exe");
        assert_eq!(view.progress.phase, "\u{fffd}]0;x");
        let e = plain_error(ClientError::Other("no\u{1b}[31m".into()));
        assert!(!e.to_string().contains('\u{1b}'), "{e}");
    }
}
