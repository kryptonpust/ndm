//! `ndm schedule`, `ndm watch`, `ndm start-now` and the schedule options of `ndm get`.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use ndm_automation::TimeZone;
use ndm_automation::jiff::{self, Timestamp};
use ndm_client::{Client, JobView};
use ndm_types::JobState;
use ndm_types::automation::{
    ConditionDefaults, JobAutomation, JobWindow, NewWatchFolder, NewWindow, TimeWindow, WAIT_POWER,
    WAIT_START_AT, WAIT_UNMETERED, WAIT_WINDOW, Weekdays, format_clock, is_automation_wait,
    parse_clock, wait_time,
};

use crate::progress;
use crate::remote::connect;
use crate::{Cli, GetArgs, short};

/// `ndm schedule ...`: the download window and the default conditions.
#[derive(Subcommand)]
pub(crate) enum ScheduleCmd {
    /// Show the download windows, the default conditions and what the daemon sees now.
    List,
    /// Add a download window: jobs started "in the window" run only inside it.
    Add {
        /// Days: `daily`, `weekdays`, `weekends`, one day (`mon`), a list (`mon,wed`) or a range (`mon-fri`).
        #[arg(long, default_value = "daily")]
        days: String,
        /// Start, local time `HH:MM`.
        #[arg(long, value_name = "HH:MM")]
        from: String,
        /// End, local time `HH:MM`. At or before the start it runs into the next day.
        #[arg(long, value_name = "HH:MM")]
        to: String,
        /// Speed cap while the window is open, e.g. `500K`, `5M` (bytes per second).
        #[arg(long, value_name = "SPEED")]
        cap: Option<String>,
    },
    /// Remove a window by its number (see `ndm schedule list`).
    Rm {
        /// Window number.
        id: i64,
    },
    /// Set the conditions new downloads get unless they say otherwise.
    Defaults {
        /// Wait for an unmetered network: `on` or `off`.
        #[arg(long, value_parser = ["on", "off"])]
        unmetered: Option<String>,
        /// Wait for mains power: `on` or `off`.
        #[arg(long, value_parser = ["on", "off"])]
        on_power: Option<String>,
    },
}

/// `ndm watch ...`: folders whose `.torrent` and link files become downloads.
#[derive(Subcommand)]
pub(crate) enum WatchCmd {
    /// Watch a folder.
    Add {
        /// The folder.
        dir: PathBuf,
        /// Where its downloads go (default: the download folder from the settings).
        #[arg(long, value_name = "DIR")]
        dest: Option<PathBuf>,
        /// Where processed files are moved: a name inside the folder or a path (default `done`).
        #[arg(long, value_name = "NAME")]
        done: Option<String>,
    },
    /// List watched folders.
    List,
    /// Stop watching a folder (by its number or its path).
    Rm {
        /// Folder number or path.
        target: String,
    },
}

/// What `ndm get --at/--in-window/--unmetered/--on-power` asked for (`None`: leave it to the defaults).
pub(crate) fn from_get(args: &GetArgs) -> Result<Option<JobAutomation>> {
    if args.at.is_none() && !args.in_window && !args.unmetered && !args.on_power {
        return Ok(None);
    }
    let start_at_ms = match &args.at {
        Some(text) => Some(parse_at(text, Timestamp::now(), &TimeZone::system())?),
        None => None,
    };
    Ok(Some(JobAutomation {
        start_at_ms,
        window: if args.in_window {
            JobWindow::Global
        } else {
            JobWindow::None
        },
        unmetered: args.unmetered,
        on_power: args.on_power,
    }))
}

/// `01:00` is the next 01:00 (today if it is still ahead); `2026-03-05 01:00` is that moment. Local time.
pub(crate) fn parse_at(text: &str, now: Timestamp, tz: &TimeZone) -> Result<i64> {
    let text = text.trim();
    let at = if text.contains(':') && !text.contains('-') {
        let minutes = parse_clock(text)?;
        ndm_automation::next_clock_time(minutes, tz, now)
            .context("that time does not exist in this time zone")?
    } else {
        let dt: jiff::civil::DateTime = text
            .replacen(' ', "T", 1)
            .parse()
            .with_context(|| format!("{text:?} is not a time like 01:00 or 2026-03-05 01:00"))?;
        tz.to_timestamp(dt)?
    };
    Ok(at.as_millisecond())
}

/// `500K`, `5M`, `1G`, `2048` (bytes) -> bytes.
pub(crate) fn parse_size(text: &str) -> Result<u64> {
    let t = text.trim();
    let (num, mult) = match t.chars().last() {
        Some('k' | 'K') => (&t[..t.len() - 1], 1_000),
        Some('m' | 'M') => (&t[..t.len() - 1], 1_000_000),
        Some('g' | 'G') => (&t[..t.len() - 1], 1_000_000_000),
        _ => (t, 1),
    };
    let n: f64 = num
        .trim()
        .parse()
        .with_context(|| format!("{text:?} is not a speed like 500K or 5M"))?;
    if n <= 0.0 {
        bail!("a speed cap must be positive");
    }
    Ok((n * mult as f64) as u64)
}

/// A moment, in the person's words: "today 01:00", "tomorrow 01:00", "Mon 02 Mar 01:00".
fn describe_time(ms: i64, now: Timestamp, tz: &TimeZone) -> String {
    let Ok(at) = Timestamp::from_millisecond(ms) else {
        return "later".into();
    };
    let (a, n) = (tz.to_datetime(at), tz.to_datetime(now));
    let clock = format!("{:02}:{:02}", a.hour(), a.minute());
    let days = a.date().duration_since(n.date()).as_hours() / 24;
    match days {
        0 => format!("today {clock}"),
        1 => format!("tomorrow {clock}"),
        _ => format!("{} {clock}", a.strftime("%a %d %b")),
    }
}

/// Why a job waits, in words. Reasons the daemon did not set pass through.
pub(crate) fn describe_wait(reason: &str) -> String {
    let now = Timestamp::now();
    let tz = TimeZone::system();
    if let Some(ms) = wait_time(reason, WAIT_START_AT) {
        return format!("starts {}", describe_time(ms, now, &tz));
    }
    if let Some(ms) = wait_time(reason, WAIT_WINDOW) {
        return format!(
            "waiting for the download window, opens {}",
            describe_time(ms, now, &tz)
        );
    }
    match reason {
        r if r == WAIT_UNMETERED => "waiting for an unmetered network".into(),
        r if r == WAIT_POWER => "waiting for power".into(),
        "disk_space" => "waiting for disk space".into(),
        "torrent_active" => "waiting for the same torrent in another job to finish".into(),
        r => format!("waiting: {r}"),
    }
}

/// `ndm get` returned because the job waits for its schedule or a condition.
pub(crate) fn report_wait(id: &str, reason: &str) -> Option<ExitCode> {
    is_automation_wait(reason).then(|| {
        println!(
            "{id}  {}; `ndm start-now {id}` starts it at once",
            describe_wait(reason)
        );
        ExitCode::SUCCESS
    })
}

/// Lines about a job's schedule for `ndm status ID`.
pub(crate) fn print_job_schedule(v: &JobView) {
    if let JobState::Waiting(r) = &v.state {
        println!("why     {}", describe_wait(r));
    }
    let Some(a) = &v.automation else { return };
    let tz = TimeZone::system();
    let now = Timestamp::now();
    if let Some(ms) = a.start_at_ms {
        println!("start   {}", describe_time(ms, now, &tz));
    }
    match &a.window {
        JobWindow::None => {}
        JobWindow::Global => println!("window  the download window"),
        JobWindow::Custom(w) => println!("window  {}", describe_window(w)),
    }
    if a.unmetered {
        println!("only    on an unmetered network");
    }
    if a.on_power {
        println!("only    on mains power");
    }
}

fn describe_window(w: &TimeWindow) -> String {
    format!(
        "{} {}-{}",
        w.days.names().join(","),
        format_clock(w.start_min),
        format_clock(w.end_min)
    )
}

fn on_off(v: &str) -> bool {
    v == "on"
}

pub(crate) async fn schedule(
    cli: &Cli,
    paths: &ndm_client::Paths,
    cmd: &ScheduleCmd,
) -> Result<ExitCode> {
    let client = connect(cli, paths).await?;
    match cmd {
        ScheduleCmd::List => {
            let v = client.automation().await?;
            if v.windows.is_empty() {
                println!("no download window (jobs started \"in the window\" run at any time)");
            }
            for w in &v.windows {
                let cap = w.cap_bps.map_or_else(String::new, |c| {
                    format!("  cap {}/s", progress::human_bytes(c))
                });
                println!("{:>3}  {}{cap}", w.id, describe_window(&w.window));
            }
            let s = &v.status;
            match (s.window_open, s.window_changes_at_ms) {
                (Some(open), Some(ms)) => println!(
                    "the window is {} ({} {})",
                    if open { "open" } else { "closed" },
                    if open { "closes" } else { "opens" },
                    describe_time(ms, Timestamp::now(), &TimeZone::system())
                ),
                (Some(open), None) => {
                    println!("the window is {}", if open { "open" } else { "closed" })
                }
                _ => {}
            }
            if let Some(c) = s.cap_bps {
                println!("speed cap now: {}/s", progress::human_bytes(c));
            }
            println!(
                "new downloads wait for: {}",
                match (v.defaults.unmetered, v.defaults.on_power) {
                    (false, false) => "nothing".to_owned(),
                    (true, false) => "an unmetered network".to_owned(),
                    (false, true) => "mains power".to_owned(),
                    (true, true) => "an unmetered network and mains power".to_owned(),
                }
            );
            println!(
                "network: {}; power: {}; time zone {}",
                match s.metered {
                    Some(true) => "metered",
                    Some(false) => "unmetered",
                    None => "unknown",
                },
                match s.on_battery {
                    Some(true) => "battery",
                    Some(false) => "mains",
                    None => "unknown",
                },
                s.time_zone
            );
        }
        ScheduleCmd::Add {
            days,
            from,
            to,
            cap,
        } => {
            let window = TimeWindow {
                days: Weekdays::parse(days)?,
                start_min: parse_clock(from)?,
                end_min: parse_clock(to)?,
            };
            let cap_bps = cap.as_deref().map(parse_size).transpose()?;
            let w = client.add_window(NewWindow { window, cap_bps }).await?;
            println!("added window {}: {}", w.id, describe_window(&w.window));
        }
        ScheduleCmd::Rm { id } => {
            client.remove_window(*id).await?;
            println!("removed window {id}");
        }
        ScheduleCmd::Defaults {
            unmetered,
            on_power,
        } => {
            let current = client.automation().await?.defaults;
            let new = ConditionDefaults {
                unmetered: unmetered.as_deref().map_or(current.unmetered, on_off),
                on_power: on_power.as_deref().map_or(current.on_power, on_off),
            };
            client.set_condition_defaults(new).await?;
            println!(
                "new downloads wait for an unmetered network: {}; for mains power: {}",
                if new.unmetered { "yes" } else { "no" },
                if new.on_power { "yes" } else { "no" }
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub(crate) async fn watch(
    cli: &Cli,
    paths: &ndm_client::Paths,
    cmd: &WatchCmd,
) -> Result<ExitCode> {
    let client = connect(cli, paths).await?;
    match cmd {
        WatchCmd::Add { dir, dest, done } => {
            let f = client
                .add_watch_folder(NewWatchFolder {
                    path: crate::absolute(dir)?.to_string_lossy().into_owned(),
                    dest: dest
                        .as_deref()
                        .map(crate::absolute)
                        .transpose()?
                        .map(|p| p.to_string_lossy().into_owned()),
                    done_dir: done.clone(),
                })
                .await?;
            println!("watching {} (number {})", f.path, f.id);
        }
        WatchCmd::List => {
            let folders = client.automation().await?.watch;
            if folders.is_empty() {
                println!("no watched folders");
            }
            for f in folders {
                println!(
                    "{:>3}  {}  ->  {}  (done: {})",
                    f.id,
                    f.path,
                    f.dest.as_deref().unwrap_or("the download folder"),
                    f.done_dir.as_deref().unwrap_or("done")
                );
            }
        }
        WatchCmd::Rm { target } => {
            let folders = client.automation().await?.watch;
            let wanted = crate::absolute(std::path::Path::new(target))
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let hit = folders
                .iter()
                .find(|f| f.id.to_string() == *target || f.path == *target || f.path == wanted);
            let Some(f) = hit else {
                bail!("no watched folder {target:?} (see `ndm watch list`)");
            };
            client.remove_watch_folder(f.id).await?;
            println!("stopped watching {}", f.path);
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub(crate) async fn start_now(cli: &Cli, paths: &ndm_client::Paths, id: &str) -> Result<ExitCode> {
    let client: Client = connect(cli, paths).await?;
    let job = client.find_job(id).await?;
    let v = client.start_now(job.id).await?;
    println!("{}  {}", short(v.id), v.state.tag());
    Ok(ExitCode::SUCCESS)
}

/// `2026-03-05 01:00` in this computer's time zone.
pub(crate) fn local_time(ms: i64) -> String {
    let at = Timestamp::from_millisecond(ms).unwrap_or(Timestamp::UNIX_EPOCH);
    let at = TimeZone::system().to_datetime(at);
    at.strftime("%Y-%m-%d %H:%M").to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn berlin() -> TimeZone {
        TimeZone::get("Europe/Berlin").expect("tz database")
    }

    fn ts(tz: &TimeZone, s: &str) -> Timestamp {
        tz.to_timestamp(s.parse().expect("datetime")).expect("ts")
    }

    #[test]
    fn at_a_clock_time_is_the_next_one() {
        let tz = berlin();
        let evening = ts(&tz, "2026-03-02T22:00:00");
        let ms = parse_at("01:00", evening, &tz).unwrap();
        assert_eq!(ms, ts(&tz, "2026-03-03T01:00:00").as_millisecond());
        let night = ts(&tz, "2026-03-02T00:30:00");
        let ms = parse_at("01:00", night, &tz).unwrap();
        assert_eq!(ms, ts(&tz, "2026-03-02T01:00:00").as_millisecond());
        // The very minute that has just begun is "now": the next one is tomorrow.
        let ms = parse_at("22:00", evening, &tz).unwrap();
        assert_eq!(ms, ts(&tz, "2026-03-03T22:00:00").as_millisecond());
    }

    #[test]
    fn at_a_date_and_time() {
        let tz = berlin();
        let now = ts(&tz, "2026-03-02T22:00:00");
        for text in ["2026-03-05 01:30", "2026-03-05T01:30"] {
            assert_eq!(
                parse_at(text, now, &tz).unwrap(),
                ts(&tz, "2026-03-05T01:30:00").as_millisecond()
            );
        }
        assert!(parse_at("soon", now, &tz).is_err());
        assert!(parse_at("25:00", now, &tz).is_err());
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("500K").unwrap(), 500_000);
        assert_eq!(parse_size("1.5M").unwrap(), 1_500_000);
        assert_eq!(parse_size("2048").unwrap(), 2048);
        assert!(parse_size("fast").is_err());
        assert!(parse_size("0").is_err());
    }

    #[test]
    fn times_in_words() {
        let tz = berlin();
        let now = ts(&tz, "2026-03-02T22:00:00");
        let d = |s: &str| describe_time(ts(&tz, s).as_millisecond(), now, &tz);
        assert_eq!(d("2026-03-02T23:15:00"), "today 23:15");
        assert_eq!(d("2026-03-03T01:00:00"), "tomorrow 01:00");
        assert_eq!(d("2026-03-06T01:00:00"), "Fri 06 Mar 01:00");
    }
}
