//! The CLI as a client of the daemon (the default; `--no-daemon` uses the
//! embedded engine in `main.rs` instead).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use ndm_client::{
    AutoStart, Client, ClientConfig, ClientError, DeleteMode, DeviceView, Event, FileFate,
    JobAction, JobView, Paths, StreamItem,
};
use ndm_types::automation::is_automation_wait;
use ndm_types::{JobId, JobState, PublisherCheck};

use crate::progress::{self, Line};
use crate::publisher;
use crate::{Cli, Command, absolute, build_request, short};

/// How long `ndm daemon stop` waits for the daemon to finish checkpointing.
const STOP_WAIT: Duration = Duration::from_secs(30);

/// Arguments that make an auto-started daemon see the same configuration as this invocation.
pub(crate) fn daemon_args(cli: &Cli) -> Result<Vec<OsString>> {
    let mut a: Vec<OsString> = Vec::new();
    let mut flag = |name: &str, value: OsString| {
        a.push(name.into());
        a.push(value);
    };
    if let Some(h) = &cli.home {
        flag("--home", absolute(h)?.into_os_string());
    }
    if let Some(p) = &cli.db {
        flag("--db", absolute(p)?.into_os_string());
    }
    if let Some(p) = &cli.cache_dir {
        flag("--cache-dir", absolute(p)?.into_os_string());
    }
    flag("--cache-mode", cli.cache_mode.clone().into());
    if let Some(n) = cli.cache_max_size {
        flag("--cache-max-size", n.to_string().into());
    }
    if let Some(n) = cli.checkpoint_interval_ms {
        flag("--checkpoint-interval-ms", n.to_string().into());
    }
    if let Some(n) = cli.hash_block {
        flag("--hash-block", n.to_string().into());
    }
    if let Some(n) = cli.debug_materialise_delay_ms {
        flag("--debug-materialise-delay-ms", n.to_string().into());
    }
    if cli.no_cache {
        a.push("--no-cache".into());
    }
    if cli.torrent_net != "internet" {
        a.push("--torrent-net".into());
        a.push(cli.torrent_net.clone().into());
    }
    if cli.mesh_net != "lan" {
        a.push("--mesh-net".into());
        a.push(cli.mesh_net.clone().into());
    }
    a.push("daemon".into());
    Ok(a)
}

fn client_config(cli: &Cli, paths: &Paths, autostart: bool) -> Result<ClientConfig> {
    let mut cfg = ClientConfig::new(paths);
    if autostart {
        let exe = std::env::current_exe().context("locating the ndm executable")?;
        cfg = cfg.with_autostart(AutoStart::new(exe, daemon_args(cli)?));
    }
    Ok(cfg)
}

/// Connect, starting the daemon when none is running.
pub(crate) async fn connect(cli: &Cli, paths: &Paths) -> Result<Client> {
    Ok(Client::connect(client_config(cli, paths, true)?).await?)
}

pub async fn run(cli: &Cli, paths: &Paths) -> Result<ExitCode> {
    // `--db` alone would only move the database: the socket and token would
    // still be the per-user ones, so we would talk to (or start) the wrong daemon.
    if cli.db.is_some() && cli.home.is_none() {
        bail!(
            "--db / NDM_DB only selects the database; the daemon's socket and token stay per-user. \
             Use --home DIR to keep everything separate, or --no-daemon to run the engine in this process"
        );
    }
    match &cli.command {
        Command::Status { id } => status(cli, paths, id.as_deref()).await,
        Command::Info { id } => status(cli, paths, Some(id)).await,
        Command::Verify { id, trust_new_key } => {
            let client = connect(cli, paths).await?;
            let job = client.find_job(id).await?;
            let v = match trust_new_key {
                Some(key) => client.verify_trusting(job.id, key).await?,
                None => client.verify(job.id).await?,
            };
            let Some(check) = v.receipt.as_ref().and_then(|r| r.publisher.as_ref()) else {
                println!("{}  not checked", short(v.id));
                return Ok(ExitCode::SUCCESS);
            };
            if matches!(check, PublisherCheck::Nothing) {
                println!(
                    "{}  no signed manifest or checksum file found for this download",
                    short(v.id)
                );
            }
            for l in publisher::lines(check, &short(v.id)) {
                println!("{l}");
            }
            Ok(if matches!(check, PublisherCheck::Mismatch { .. }) {
                ExitCode::from(3)
            } else {
                ExitCode::SUCCESS
            })
        }
        Command::Agent { cmd } => crate::agent::run(cli, paths, cmd).await,
        Command::Mcp { agent } => {
            ndm_mcp::serve_stdio(client_config(cli, paths, true)?, agent.clone()).await?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Get(args) if ndm_sources::Spec::parse(&args.url).is_some() => {
            crate::hub::get(cli, paths, args).await
        }
        Command::Get(args) => {
            let req = build_request(args)?;
            let client = connect(cli, paths).await?;
            if args.dry_run {
                return crate::video::list(&client, &req).await;
            }
            if let Some(device) = &args.device {
                let req = crate::devices::relocated(req, args)?;
                return crate::devices::get(&client, device, args, &[req]).await;
            }
            let automation = crate::automation::from_get(args)?;
            let scheduled = automation.is_some();
            let sub = client.submit_with(&req, args.force, automation).await?;
            let job = sub.job;
            if !sub.created
                && job.state == JobState::Done
                && let Some(r) = &job.receipt
            {
                println!("already downloaded: {}", r.path.display());
                crate::print_digests(r, 7);
                return Ok(ExitCode::SUCCESS);
            }
            // A wait for a schedule or a condition is on purpose: only an explicit
            // `ndm resume` or `ndm start-now` lifts it.
            if args.no_wait && matches!(&job.state, JobState::Waiting(r) if is_automation_wait(r)) {
                println!(
                    "{}  {}; `ndm start-now {}` starts it at once",
                    short(job.id),
                    crate::automation::describe_wait(match &job.state {
                        JobState::Waiting(r) => r,
                        _ => "",
                    }),
                    short(job.id)
                );
                return Ok(ExitCode::SUCCESS);
            }
            // Asking again with a schedule must not start a paused job at once.
            if !scheduled
                && (matches!(job.state, JobState::Paused)
                    || matches!(&job.state, JobState::Waiting(r) if !is_automation_wait(r)))
            {
                eprintln!("resuming the existing job {}", short(job.id));
                client.resume(job.id).await?;
            }
            if args.no_wait {
                println!("{}", job.id);
                return Ok(ExitCode::SUCCESS);
            }
            follow(&client, &[job.id]).await
        }
        Command::Devices { cmd } => crate::devices::run(cli, paths, cmd.as_ref()).await,
        Command::Fetch { id, from, output } => {
            let client = connect(cli, paths).await?;
            crate::devices::fetch(&client, id, from, output).await
        }
        Command::Pause {
            id,
            device: Some(d),
            ..
        } => {
            let client = connect(cli, paths).await?;
            crate::devices::control(&client, d, id, JobAction::Pause).await
        }
        Command::Cancel {
            id,
            device: Some(d),
        } => {
            let client = connect(cli, paths).await?;
            crate::devices::control(&client, d, id, JobAction::Cancel).await
        }
        Command::Resume {
            id: Some(id),
            device: Some(d),
            ..
        } => {
            let client = connect(cli, paths).await?;
            crate::devices::control(&client, d, id, JobAction::Resume).await
        }
        Command::List { all_devices: true } => {
            let client = connect(cli, paths).await?;
            crate::devices::list_all(&client).await
        }
        Command::List { .. } => {
            let client = connect(cli, paths).await?;
            print_table(&client.list_jobs().await?.jobs);
            Ok(ExitCode::SUCCESS)
        }
        Command::Resume { id, no_wait, .. } => {
            let client = connect(cli, paths).await?;
            let ids = match id {
                Some(prefix) => {
                    let job = client.find_job(prefix).await?;
                    client.resume(job.id).await?;
                    vec![job.id]
                }
                None => {
                    let mut ids = Vec::new();
                    for j in client.list_jobs().await?.jobs {
                        // Jobs waiting for their time or a condition keep waiting;
                        // `ndm resume ID` or `ndm start-now ID` starts one.
                        let resumable = match &j.state {
                            JobState::Paused => true,
                            JobState::Waiting(r) => !is_automation_wait(r),
                            _ => false,
                        };
                        if resumable {
                            client.resume(j.id).await?;
                            ids.push(j.id);
                        }
                    }
                    if ids.is_empty() {
                        println!("nothing to resume");
                        return Ok(ExitCode::SUCCESS);
                    }
                    ids
                }
            };
            if *no_wait {
                return Ok(ExitCode::SUCCESS);
            }
            follow(&client, &ids).await
        }
        Command::Pause { id, force, .. } => {
            let client = connect(cli, paths).await?;
            let job = client.find_job(id).await?;
            let starts_over = !job.request.source.is_torrent()
                && job.state == JobState::Transferring
                && job.progress.bytes_done > 0
                && job.resolved.as_ref().is_some_and(|r| !r.accepts_ranges);
            if starts_over && !force {
                bail!(
                    "the server cannot continue a paused download: the {} downloaded so far would be lost. Add --force to pause anyway",
                    progress::human_bytes(job.progress.bytes_done)
                );
            }
            let v = client.pause(job.id).await?;
            println!(
                "{}  {}  {} downloaded",
                short(v.id),
                v.state.tag(),
                progress::human_bytes(v.progress.bytes_done)
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Helpers { id, with, none, .. } => {
            let client = connect(cli, paths).await?;
            let job = client.find_job(id).await?;
            let together = (!none).then(|| ndm_types::Together {
                devices: (!with.is_empty()).then(|| with.clone()),
            });
            let v = client.set_helpers(job.id, together).await?;
            let who = if *none {
                "only this device downloads it from now on".to_owned()
            } else if with.is_empty() {
                "all your devices may help with it".to_owned()
            } else {
                format!("{} may help with it", with.join(", "))
            };
            println!("{}  {who}", short(v.id));
            Ok(ExitCode::SUCCESS)
        }
        Command::Cancel { id, .. } => {
            let client = connect(cli, paths).await?;
            let job = client.find_job(id).await?;
            let v = client.cancel(job.id).await?;
            println!("{}  {}", short(v.id), v.state.tag());
            Ok(ExitCode::SUCCESS)
        }
        Command::Rm {
            id,
            trash,
            permanent,
        } => {
            let client = connect(cli, paths).await?;
            let job = client.find_job(id).await?;
            let mode = if *permanent {
                DeleteMode::Permanent
            } else if *trash {
                DeleteMode::Trash
            } else {
                DeleteMode::ListOnly
            };
            let out = client.delete_with(job.id, mode).await?;
            let what = match (out.file, out.path.as_deref()) {
                (FileFate::Trashed, Some(p)) => format!("moved {p} to the trash"),
                (FileFate::Deleted, Some(p)) => format!("deleted {p}"),
                (FileFate::Kept, Some(p)) => format!("kept {p}"),
                _ => "no file".to_owned(),
            };
            println!("{}  removed from the list; {what}", short(job.id));
            Ok(ExitCode::SUCCESS)
        }
        Command::Limit { id, down, up } => {
            let client = connect(cli, paths).await?;
            crate::torrent::limit(&client, id, down.as_deref(), up.as_deref()).await
        }
        Command::Files {
            id,
            select,
            all,
            first,
        } => {
            let client = connect(cli, paths).await?;
            crate::torrent::files(&client, id, select.as_deref(), *all, first.as_deref()).await
        }
        Command::Play { id, file, link } => {
            let client = connect(cli, paths).await?;
            let job = client.find_job(id).await?;
            let l = client.play(job.id, *file).await?;
            if *link {
                println!("{}", l.url);
            } else {
                ndm_link::player::play(&l.url, &l.media_type).map_err(anyhow::Error::msg)?;
                println!("playing {}", l.name);
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::StartNow { id } => crate::automation::start_now(cli, paths, id).await,
        Command::Schedule { cmd } => crate::automation::schedule(cli, paths, cmd).await,
        Command::Watch { cmd } => crate::automation::watch(cli, paths, cmd).await,
        Command::Cache { .. }
        | Command::Daemon { .. }
        | Command::NativeHost { .. }
        | Command::Update { .. } => {
            unreachable!("handled in main")
        }
    }
}

/// `ndm daemon stop`.
pub async fn stop(cli: &Cli, paths: &Paths) -> Result<ExitCode> {
    let client = match Client::connect(client_config(cli, paths, false)?).await {
        Ok(c) => c,
        Err(e) if e.is_not_running() => {
            println!("the daemon is not running");
            return Ok(ExitCode::SUCCESS);
        }
        Err(e) => return Err(e.into()),
    };
    client.shutdown().await?;
    let deadline = tokio::time::Instant::now() + STOP_WAIT;
    while client.version().await.is_ok() {
        if tokio::time::Instant::now() > deadline {
            bail!("the daemon did not stop within {STOP_WAIT:?}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    println!("the daemon stopped");
    Ok(ExitCode::SUCCESS)
}

/// The "is it answering" half of `ndm daemon status`.
pub async fn daemon_status(cli: &Cli, paths: &Paths) -> Result<ExitCode> {
    match Client::connect(client_config(cli, paths, false)?).await {
        Ok(c) => {
            let v = c.daemon_version();
            println!(
                "daemon: running (ndm {}, API v{}, pid {}) on {}",
                v.daemon_version,
                v.api_version,
                v.pid,
                paths.endpoint.display()
            );
            Ok(ExitCode::SUCCESS)
        }
        Err(e) if e.is_not_running() => {
            println!("daemon: not running");
            Ok(ExitCode::FAILURE)
        }
        Err(e) => Err(e.into()),
    }
}

async fn status(cli: &Cli, paths: &Paths, id: Option<&str>) -> Result<ExitCode> {
    let client = match Client::connect(client_config(cli, paths, false)?).await {
        Ok(c) => c,
        Err(ClientError::NotRunning(_)) => {
            println!("the daemon is not running; any command that needs it starts it");
            return Ok(ExitCode::FAILURE);
        }
        Err(e) => return Err(e.into()),
    };
    if let Some(prefix) = id {
        let v = client.find_job(prefix).await?;
        print_job(&v);
        return Ok(ExitCode::SUCCESS);
    }
    let d = client.daemon_version();
    println!(
        "daemon  ndm {} (API v{}), pid {}",
        d.daemon_version, d.api_version, d.pid
    );
    println!("socket  {}", paths.endpoint.display());
    let jobs = client.list_jobs().await?.jobs;
    let mut counts: Vec<(&'static str, usize)> = Vec::new();
    for j in &jobs {
        let tag = j.state.tag();
        match counts.iter_mut().find(|(t, _)| *t == tag) {
            Some((_, n)) => *n += 1,
            None => counts.push((tag, 1)),
        }
    }
    let summary: Vec<String> = counts.iter().map(|(t, n)| format!("{n} {t}")).collect();
    println!(
        "jobs    {} ({})",
        jobs.len(),
        if summary.is_empty() {
            "none".into()
        } else {
            summary.join(", ")
        }
    );
    Ok(ExitCode::SUCCESS)
}

/// A download may come from another device, and so may its names and messages.
fn shown(v: &JobView) -> JobView {
    crate::devices::clean(v).unwrap_or_else(|_| v.clone())
}

fn print_job(v: &JobView) {
    let v = &shown(v);
    let url = v.request.source.display();
    println!("job     {}", v.id);
    println!("url     {url}");
    println!("state   {}", state_label(&v.state));
    if let JobState::Failed(e) = &v.state {
        println!("error   {e}");
    }
    crate::automation::print_job_schedule(v);
    let p = &v.progress;
    match p.total {
        Some(t) => println!(
            "done    {} of {}",
            progress::human_bytes(p.bytes_done),
            progress::human_bytes(t)
        ),
        None => println!("done    {}", progress::human_bytes(p.bytes_done)),
    }
    if v.resolved.as_ref().is_some_and(|r| !r.accepts_ranges)
        && !v.request.source.is_torrent()
        && v.receipt.is_none()
    {
        println!(
            "note    this server cannot send parts of a file: one connection, a pause starts over, and it can be played only when finished"
        );
    }
    if let Some(t) = &v.request.policy.together
        && v.receipt.is_none()
    {
        let who = match &t.devices {
            None => "all your devices",
            Some(_) => "only the chosen devices",
        };
        println!("helpers {who}");
    }
    for l in together_lines(v) {
        println!("{l}");
    }
    if p.speed_bps > 0 {
        println!("speed   {}/s", progress::human_bytes(p.speed_bps));
    }
    if let Some(r) = &v.receipt {
        println!("file    {}", r.path.display());
        crate::print_digests(r, 8);
        if r.verified == Some(true) {
            println!("verified against the expected digest");
        }
        for l in publisher::lines_of(r) {
            println!("{l}");
        }
    }
}

/// Which devices fetched what, or why only this one did.
fn together_lines(v: &JobView) -> Vec<String> {
    let Some(t) = v.resolved.as_ref().and_then(|r| r.together.as_ref()) else {
        return Vec::new();
    };
    let mut out: Vec<String> = t.note.iter().map(|n| format!("note    {n}")).collect();
    for d in &t.devices {
        let speed = if d.speed_bps > 0 {
            format!(", {}/s now", progress::human_bytes(d.speed_bps))
        } else {
            String::new()
        };
        out.push(format!(
            "device  {}{}: {}{speed}",
            d.name,
            if d.this { " (this one)" } else { "" },
            progress::human_bytes(d.bytes)
        ));
    }
    out
}

fn state_label(s: &JobState) -> String {
    match s {
        JobState::Failed(e) => format!("failed ({:?})", e.class).to_lowercase(),
        s => s.tag().to_string(),
    }
}

fn print_table(jobs: &[JobView]) {
    if jobs.is_empty() {
        println!("no jobs");
        return;
    }
    println!("{:<8}  {:<13}  {:>10}  TARGET", "ID", "STATE", "SIZE");
    for row in rows(jobs) {
        println!("{row}");
    }
}

/// One line per job, for a table.
pub(crate) fn rows(jobs: &[JobView]) -> impl Iterator<Item = String> {
    jobs.iter().map(|j| {
        let j = &shown(j);
        let url = j.request.source.display();
        let (size, target) = match (&j.receipt, &j.resolved) {
            (Some(r), _) => (Some(r.size), r.path.display().to_string()),
            (None, Some(res)) => (res.size, res.filename.clone()),
            (None, None) => (None, url.to_string()),
        };
        format!(
            "{:<8}  {:<13}  {:>10}  {}",
            short(j.id),
            state_label(&j.state),
            size.map_or_else(|| "?".into(), progress::human_bytes),
            target
        )
    })
}

/// Not working any more (done, failed, paused, ...): nothing more to wait for.
fn settled(s: &JobState) -> bool {
    !(matches!(s, JobState::Queued) || s.is_in_flight())
}

/// Print how a settled job ended; the exit code mirrors the embedded mode.
fn report(v: &JobView, multi: bool) -> ExitCode {
    let v = &shown(v);
    let id = short(v.id);
    match &v.state {
        JobState::Done => {
            let Some(r) = &v.receipt else {
                eprintln!("{id}  done (no receipt)");
                return ExitCode::FAILURE;
            };
            if multi {
                println!("{id}  done  {}", r.path.display());
            } else {
                println!("{}", r.path.display());
                println!("size   {}", progress::human_bytes(r.size));
                crate::print_digests(r, 7);
                for l in together_lines(v) {
                    println!("{l}");
                }
                if r.from_cache {
                    println!("served from the local cache (no download)");
                }
                if r.verified == Some(true) {
                    println!("verified against the expected digest");
                }
            }
            ExitCode::SUCCESS
        }
        JobState::Paused => {
            eprintln!("{id}  paused; run `ndm resume {id}` to continue");
            ExitCode::from(130)
        }
        JobState::Waiting(why) => {
            if let Some(code) = crate::automation::report_wait(&id, why) {
                return code;
            }
            eprintln!(
                "{id}  {}; run `ndm resume {id}` once resolved",
                crate::automation::describe_wait(why)
            );
            ExitCode::FAILURE
        }
        JobState::Failed(e) => {
            eprintln!("{id}  failed: {e}");
            ExitCode::FAILURE
        }
        JobState::Cancelled => {
            eprintln!("{id}  cancelled");
            ExitCode::FAILURE
        }
        _ => ExitCode::FAILURE,
    }
}

/// Show the progress of `ids` until each has settled. Ctrl-C pauses them
/// (like the embedded mode); the daemon keeps running either way.
pub(crate) async fn follow(client: &Client, ids: &[JobId]) -> Result<ExitCode> {
    follow_on(client, ids, None).await
}

/// [`follow`] for jobs on another device: Ctrl-C only stops watching.
pub(crate) async fn follow_on(
    client: &Client,
    ids: &[JobId],
    device: Option<&DeviceView>,
) -> Result<ExitCode> {
    let snapshot = || async {
        crate::devices::said(match device {
            Some(d) => client.device_jobs(&d.id).await,
            None => client.list_jobs().await,
        })
    };
    // Snapshot first, then the stream from the snapshot's cursor: no gap.
    let list = snapshot().await?;
    let mut views: HashMap<JobId, JobView> = list
        .jobs
        .into_iter()
        .filter(|j| ids.contains(&j.id))
        .map(|j| (j.id, j))
        .collect();
    let from = Some((list.epoch, list.seq));
    let mut stream = match device {
        Some(d) => client.device_events(&d.id, from),
        None => client.events(from),
    };
    let multi = ids.len() > 1;
    let mut reported: HashSet<JobId> = HashSet::new();
    let mut worst = ExitCode::SUCCESS;
    let mut redraw = tokio::time::interval(Duration::from_millis(250));
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    let mut drawn = false;
    loop {
        for id in ids {
            let Some(v) = views.get(id) else {
                bail!("job {} disappeared", short(*id));
            };
            if settled(&v.state) && reported.insert(*id) {
                if drawn {
                    eprint!("\r\x1b[2K");
                    drawn = false;
                }
                let code = report(v, multi);
                if code != ExitCode::SUCCESS {
                    worst = code;
                }
            }
        }
        if reported.len() == ids.len() {
            return Ok(worst);
        }
        tokio::select! {
            item = stream.next() => match item.map_err(crate::devices::plain_error)? {
                StreamItem::Event(env) => match crate::devices::clean(&env.event)? {
                    Event::JobAdded { job } | Event::JobChanged { job } => {
                        if ids.contains(&job.id) {
                            views.insert(job.id, job);
                        }
                    }
                    Event::JobProgress { progress } => {
                        if let Some(v) = views.get_mut(&progress.job_id) {
                            v.progress = progress;
                        }
                    }
                    Event::JobRemoved { id } => {
                        if ids.contains(&id) {
                            bail!("job {} was deleted", short(id));
                        }
                    }
                    Event::SettingsChanged { .. } | Event::AutomationChanged => {}
                },
                StreamItem::Resync { .. } => {
                    for j in snapshot().await?.jobs {
                        if ids.contains(&j.id) {
                            views.insert(j.id, j);
                        }
                    }
                }
                StreamItem::Connected { .. } | StreamItem::Disconnected { .. } => {}
            },
            _ = redraw.tick() => {
                let live: Vec<&JobView> = ids
                    .iter()
                    .filter(|id| !reported.contains(id))
                    .filter_map(|id| views.get(id))
                    .collect();
                if let [only] = live.as_slice() {
                    let p = &only.progress;
                    let line = Line {
                        filename: &p.filename,
                        bytes_done: p.bytes_done,
                        total: p.total,
                        phase: if p.phase.is_empty() { only.state.tag() } else { &p.phase },
                    };
                    eprint!("\r\x1b[2K{}", progress::render(&line, p.speed_bps as f64));
                } else {
                    eprint!("\r\x1b[2K{} of {} jobs still running", live.len(), ids.len());
                }
                drawn = true;
                let _ = std::io::Write::flush(&mut std::io::stderr());
            }
            _ = &mut ctrl_c => {
                eprint!("\r\x1b[2K");
                if let Some(d) = device {
                    eprintln!("the download goes on on {}; `ndm list --all-devices` shows it", d.name);
                    return Ok(ExitCode::from(130));
                }
                for id in ids.iter().filter(|id| !reported.contains(id)) {
                    if let Err(e) = client.pause(*id).await {
                        eprintln!("could not pause {}: {e}", short(*id));
                    } else {
                        eprintln!("paused {}; run `ndm resume {}` to continue", short(*id), short(*id));
                    }
                }
                return Ok(ExitCode::from(130));
            }
        }
    }
}
