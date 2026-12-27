//! `ndm` — the command line, and the `ndm daemon` entry point.

mod agent;
mod automation;
mod devices;
mod hub;
mod native_host;
mod progress;
mod publisher;
mod remote;
mod torrent;
mod update;
mod video;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use ndm_engine::{
    CacheConfig, CacheMode, Engine, EngineConfig, JobOutcome, Progress, QueueObserver,
};
use ndm_proto::Paths;
use ndm_store::{JobRecord, Store};
use ndm_types::{Cookies, Destination, Digest, HashAlgo, JobId, JobRequest, JobState, Source};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// NDM download manager.
#[derive(Parser)]
#[command(name = "ndm", version, about)]
struct Cli {
    /// Keep everything (database, cache, socket, token, logs) under this
    /// directory instead of the per-user locations.
    #[arg(long, global = true, env = "NDM_HOME", value_name = "DIR")]
    home: Option<PathBuf>,
    /// Path of the job database (default: the per-user data directory).
    #[arg(long, global = true, env = "NDM_DB")]
    db: Option<PathBuf>,
    /// Content-addressed cache directory (default: the per-user cache directory).
    #[arg(long, global = true, env = "NDM_CACHE_DIR")]
    cache_dir: Option<PathBuf>,
    /// Disable the cache (no dedup, no `--cache-only`).
    #[arg(long, global = true)]
    no_cache: bool,
    /// `on`: blobs stay in the cache and destinations are reflinks/copies;
    /// `off`: files are moved to the destination and indexed in place.
    #[arg(long, global = true, default_value = "on", value_parser = ["on", "off"])]
    cache_mode: String,
    /// Evict least-recently-used blobs beyond this many bytes after each download.
    #[arg(long, global = true, value_name = "BYTES")]
    cache_max_size: Option<u64>,
    /// How often progress is made durable (milliseconds). Mostly for tests.
    #[arg(long, global = true, hide = true, value_name = "MS")]
    checkpoint_interval_ms: Option<u64>,
    /// Hash-checkpoint block size in bytes (power of two). Mostly for tests.
    #[arg(long, global = true, hide = true, value_name = "BYTES")]
    hash_block: Option<u64>,
    /// Sleep inside materialisation (milliseconds). Crash tests only.
    #[arg(long, global = true, hide = true, value_name = "MS")]
    debug_materialise_delay_ms: Option<u64>,
    /// How BitTorrent reaches the network: `internet`, `local` (loopback only,
    /// no DHT or trackers; tests) or `off`.
    #[arg(
        long,
        global = true,
        hide = true,
        env = "NDM_TORRENT_NET",
        default_value = "internet",
        value_parser = ["internet", "local", "off"]
    )]
    torrent_net: String,
    /// How your other devices are reached: `lan`, `loopback` (tests) or `off`.
    #[arg(
        long,
        global = true,
        hide = true,
        env = "NDM_MESH_NET",
        default_value = "lan",
        value_parser = ["lan", "loopback", "off"]
    )]
    mesh_net: String,
    /// Run the engine inside this process instead of using the daemon.
    #[arg(long, global = true)]
    no_daemon: bool,
    /// More logging (-v info, -vv debug).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Download a URL, a magnet link, a Hugging Face repository (`hf://ORG/NAME`) or
    /// the files of a GitHub release (`gh://OWNER/REPO`).
    Get(Box<GetArgs>),
    /// Serve AI agents: a Model Context Protocol server on stdin/stdout. Agents start
    /// it themselves, for example with `claude mcp add ndm -- ndm mcp`.
    Mcp {
        /// Act as this agent, with its limits (see `ndm agent`).
        #[arg(long, value_name = "NAME", default_value = ndm_client::DEFAULT_AGENT)]
        agent: String,
    },
    /// Limit what AI agents may download, and where to.
    Agent {
        #[command(subcommand)]
        cmd: agent::AgentCmd,
    },
    /// Inspect or trim the content-addressed cache.
    Cache {
        #[command(subcommand)]
        action: CacheCmd,
    },
    /// Run the NDM daemon in the foreground, or manage its per-user service.
    Daemon {
        #[command(subcommand)]
        cmd: Option<DaemonCmd>,
    },
    /// The program browser extensions talk to (native messaging), and its installation.
    NativeHost {
        #[command(subcommand)]
        cmd: native_host::NativeHostCmd,
    },
    /// Check for a new version of NDM and install it.
    Update {
        #[command(subcommand)]
        cmd: update::UpdateCmd,
    },
    /// Your other devices: let them in, name them, take them out. They can then start
    /// downloads on each other and copy finished files.
    Devices {
        #[command(subcommand)]
        cmd: Option<devices::DevicesCmd>,
    },
    /// Copy the file of a finished download from another of your devices. An interrupted
    /// copy continues when you run the same command again.
    Fetch {
        /// Id of the download over there, or a unique prefix (see `ndm list --all-devices`).
        id: String,
        /// Name or id of the device.
        #[arg(long, value_name = "NAME")]
        from: String,
        /// Folder to save into.
        #[arg(short, long, default_value = ".")]
        output: PathBuf,
    },
    /// List jobs.
    List {
        /// Those of your other devices too.
        #[arg(long)]
        all_devices: bool,
    },
    /// Resume interrupted jobs (all of them, or the one given by id / id prefix).
    Resume {
        /// Job id or unique prefix.
        id: Option<String>,
        /// Queue the job(s) with the daemon and return at once.
        #[arg(long)]
        no_wait: bool,
        /// Resume it on this other device of yours.
        #[arg(long, value_name = "NAME", requires = "id")]
        device: Option<String>,
    },
    /// Pause a job (daemon only).
    Pause {
        /// Job id or unique prefix.
        id: String,
        /// Also when the server cannot continue it, so that it starts over.
        #[arg(long)]
        force: bool,
        /// Pause it on this other device of yours.
        #[arg(long, value_name = "NAME", conflicts_with = "force")]
        device: Option<String>,
    },
    /// Let your other devices help with a download that has begun, or no longer (daemon
    /// only). It keeps what it has; a paused one asks them when it is resumed.
    #[command(group(clap::ArgGroup::new("who").required(true).args(["all", "with", "none"])))]
    Helpers {
        /// Job id or unique prefix.
        id: String,
        /// Every device of yours that is on and willing may help.
        #[arg(long)]
        all: bool,
        /// Only these devices may help.
        #[arg(long, value_name = "NAME,...", value_delimiter = ',')]
        with: Vec<String>,
        /// Only this device downloads it.
        #[arg(long)]
        none: bool,
    },
    /// Cancel a job (daemon only).
    Cancel {
        /// Job id or unique prefix.
        id: String,
        /// Cancel it on this other device of yours.
        #[arg(long, value_name = "NAME")]
        device: Option<String>,
    },
    /// Remove a job from the list (daemon only). A finished download's file is kept
    /// unless `--trash` or `--permanent` says otherwise.
    Rm {
        /// Job id or unique prefix.
        id: String,
        /// Also move the file (or the partial file) to the trash.
        #[arg(long, conflicts_with = "permanent")]
        trash: bool,
        /// Also delete the file (or the partial file) for good.
        #[arg(long)]
        permanent: bool,
    },
    /// Play a video or audio file, also while it is still being downloaded.
    Play {
        /// Job id or unique prefix.
        id: String,
        /// Which file of a torrent (its number in `ndm files`); the main video by default.
        #[arg(long, value_name = "FILE")]
        file: Option<u32>,
        /// Print the link instead of starting a player.
        #[arg(long)]
        link: bool,
    },
    /// List the files of a torrent job; `--select` changes which are downloaded.
    Files {
        /// Job id or unique prefix.
        id: String,
        /// Download exactly these files, e.g. `1,3` or `0-4,7` (indices from the list).
        #[arg(long, value_name = "FILES")]
        select: Option<String>,
        /// Download all files.
        #[arg(long, conflicts_with = "select")]
        all: bool,
        /// Download these before the rest; an empty value (`--first ""`) forgets the order.
        #[arg(long, value_name = "FILES")]
        first: Option<String>,
    },
    /// Show or set the speed limits of a job (daemon only). A limit you leave out
    /// stays as it is; `off` removes it. Sizes take K, M, G (1024-based), e.g. `2M`.
    /// A torrent's limits (download and upload) must be at least 16K.
    Limit {
        /// Job id or unique prefix.
        id: String,
        /// Download limit in bytes per second, e.g. `2M`, or `off`.
        #[arg(long, value_name = "RATE")]
        down: Option<String>,
        /// Upload limit in bytes per second (torrents only), e.g. `500K`, or `off`.
        #[arg(long, value_name = "RATE")]
        up: Option<String>,
    },
    /// Show one job in detail, or the daemon and a summary of its jobs.
    Status {
        /// Job id or unique prefix.
        id: Option<String>,
    },
    /// Show one job in detail, including what the file checks found.
    Info {
        /// Job id or unique prefix.
        id: String,
    },
    /// Check a finished download against what its site publishes again: the site's signed
    /// manifest and a checksum file beside it (daemon only). Information only: the file
    /// is never touched. Exit status 3 on a mismatch.
    Verify {
        /// Job id or unique prefix.
        id: String,
        /// Trust this key as the site's signing key from now on. Use the id a previous
        /// check named when the site's key changed and you expected it to.
        #[arg(long, value_name = "KEY_ID")]
        trust_new_key: Option<String>,
    },
    /// Start a waiting job now, whatever its schedule and conditions say (daemon only).
    StartNow {
        /// Job id or unique prefix.
        id: String,
    },
    /// The download window and the conditions new downloads wait for (daemon only).
    Schedule {
        #[command(subcommand)]
        cmd: automation::ScheduleCmd,
    },
    /// Folders whose `.torrent` and link files become downloads (daemon only).
    Watch {
        #[command(subcommand)]
        cmd: automation::WatchCmd,
    },
}

/// Arguments of `ndm get`.
#[derive(clap::Args)]
struct GetArgs {
    /// http:// or https:// URL, a `magnet:` link, or the path of a `.torrent` file.
    /// An `.m3u8` or `.mpd` address is saved as the video it describes.
    url: String,
    /// Videos sent in pieces: the largest picture height wanted, e.g. `720` (default:
    /// 1080). `--dry-run` lists what there is.
    #[arg(long, value_name = "PIXELS")]
    height: Option<u32>,
    /// Torrents: download only these files, e.g. `1,3` or `0-4,7` (see `ndm files`).
    #[arg(long, value_name = "FILES")]
    select: Option<String>,
    /// Torrents: a peer to try first, `ip:port`. Repeatable.
    #[arg(long = "peer", value_name = "IP:PORT")]
    peers: Vec<String>,
    /// Output directory.
    #[arg(short, long, default_value = ".")]
    output: PathBuf,
    /// Download on this other device of yours, into its download folder (`-o` names a
    /// subfolder). See `ndm devices`.
    #[arg(long, value_name = "NAME")]
    device: Option<String>,
    /// Download here with the help of your other devices: each fetches parts over its own
    /// internet connection. Helps when they are on different lines; when not, this one
    /// does it alone and says why.
    #[arg(long, conflicts_with = "device")]
    all_devices: bool,
    /// Like `--all-devices`, but only these may help (names or ids, separated by commas).
    #[arg(
        long,
        value_name = "NAME,...",
        value_delimiter = ',',
        conflicts_with = "device"
    )]
    with: Vec<String>,
    /// Expected SHA-256 (hex); the download fails if it does not match.
    #[arg(long, value_name = "HEX")]
    sha256: Option<String>,
    /// Expected BLAKE3 (hex).
    #[arg(long, value_name = "HEX")]
    blake3: Option<String>,
    /// Parallel connections.
    #[arg(short = 'c', long, default_value_t = 8)]
    connections: u32,
    /// Start a new job even if an identical one already finished.
    #[arg(long)]
    force: bool,
    /// With hf:// or gh://: only files matching this pattern (`*.safetensors`). Repeatable.
    #[arg(long, value_name = "PATTERN")]
    include: Vec<String>,
    /// With hf:// or gh://: leave out files matching this pattern. Repeatable.
    #[arg(long, value_name = "PATTERN")]
    exclude: Vec<String>,
    /// With hf:// or gh://: list the files and their sizes; with a video in pieces:
    /// its qualities. Downloads nothing.
    #[arg(long)]
    dry_run: bool,
    /// Compute the file's SHA-256 and BLAKE3 and keep a copy in the cache. Off by
    /// default (or as the settings say); `--sha256`, `--blake3` and `--cache-only` imply it.
    #[arg(long)]
    hash: bool,
    /// Fetch a video or audio file from the front, so that `ndm play` can show it while the
    /// rest arrives. Somewhat slower. (Torrents always do this.)
    #[arg(long)]
    play_early: bool,
    /// Another address of the same file; parts are fetched from every address that
    /// proves to serve it. Repeatable. Give `--sha256` too if you can.
    #[arg(long = "mirror", value_name = "URL")]
    mirrors: Vec<String>,
    /// Cookie(s) for this download only: `name=value`, or a `Cookie:` header
    /// value (`a=1; b=2`). Repeatable. Visible in the process list: prefer
    /// `--cookie-file` or the NDM_COOKIE environment variable.
    #[arg(
        long = "cookie",
        value_name = "COOKIE",
        env = "NDM_COOKIE",
        hide_env_values = true
    )]
    cookies: Vec<String>,
    /// Cookies from a Netscape/curl `cookies.txt`.
    #[arg(long, value_name = "FILE")]
    cookie_file: Option<PathBuf>,
    /// Keep the file in the cache only (no destination file); prints the blob path.
    #[arg(long)]
    cache_only: bool,
    /// Submit to the daemon and return at once instead of following the download.
    #[arg(long)]
    no_wait: bool,
    /// Do not start before this local time: `01:00` (the next one) or `2026-03-05 01:00`.
    #[arg(long, value_name = "TIME")]
    at: Option<String>,
    /// Only run inside the download window (see `ndm schedule`).
    #[arg(long)]
    in_window: bool,
    /// Wait for an unmetered network (not a hotspot or a capped connection).
    #[arg(long)]
    unmetered: bool,
    /// Wait until the computer runs on mains power.
    #[arg(long)]
    on_power: bool,
}

#[derive(Subcommand)]
enum DaemonCmd {
    /// Run in the foreground (the default; what the service runs).
    Run,
    /// Install the per-user service (systemd user unit / launchd agent) and start it.
    Install {
        /// Install but do not start it now.
        #[arg(long)]
        no_start: bool,
    },
    /// Stop and remove the per-user service.
    Uninstall,
    /// Show whether the service is installed and whether the daemon answers.
    Status,
    /// Ask the running daemon to exit (jobs are checkpointed and resume at the next start).
    Stop,
}

#[derive(Subcommand)]
enum CacheCmd {
    /// List cached blobs (least recently used first).
    Ls,
    /// Evict least-recently-used blobs until at most `--max-size` bytes remain.
    Gc {
        /// Size budget in bytes.
        #[arg(long, value_name = "BYTES")]
        max_size: u64,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    if let Some(code) = ndm_client::start_apart() {
        return code;
    }
    let cli = Cli::parse();
    // The daemon logs to a file (see `ndm_daemon::logging`).
    if !matches!(
        cli.command,
        Command::Daemon {
            cmd: None | Some(DaemonCmd::Run)
        }
    ) {
        init_tracing(cli.verbose);
    }
    match run(cli).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn init_tracing(verbose: u8) {
    let default = match verbose {
        0 => "warn",
        1 => "info",
        _ => "debug",
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

/// Where everything lives: `--home` / `NDM_HOME` or the per-user defaults,
/// with `--db` and `--cache-dir` overriding single entries.
fn resolve_paths(cli: &Cli) -> Result<Paths> {
    let mut paths = Paths::resolve(cli.home.as_deref())
        .context("cannot determine the per-user directories; pass --home")?;
    if let Some(db) = &cli.db {
        paths.db = db.clone();
    }
    if let Some(dir) = &cli.cache_dir {
        paths.cache_dir = dir.clone();
    }
    Ok(paths)
}

fn cache_config(cli: &Cli, paths: &Paths) -> Result<Option<CacheConfig>> {
    if cli.no_cache {
        return Ok(None);
    }
    Ok(Some(CacheConfig {
        dir: absolute(&paths.cache_dir)?,
        mode: if cli.cache_mode == "off" {
            CacheMode::Off
        } else {
            CacheMode::On
        },
        max_bytes: cli.cache_max_size,
    }))
}

/// Engine tunables from the command line (shared by embedded mode and the daemon).
fn engine_config(cli: &Cli, paths: &Paths) -> Result<EngineConfig> {
    let mut cfg = EngineConfig {
        cache: cache_config(cli, paths)?,
        youtube: Some(ndm_engine::YouTubeConfig {
            program: std::env::var_os("NDM_YT_DLP").map(Into::into),
            keep_in: paths.db.parent().map(|d| d.join("yt-dlp")),
        }),
        ..EngineConfig::default()
    };
    if let Some(ms) = cli.checkpoint_interval_ms {
        cfg.checkpoint_interval = std::time::Duration::from_millis(ms.max(1));
    }
    if let Some(ms) = cli.debug_materialise_delay_ms {
        cfg.debug_materialise_delay = std::time::Duration::from_millis(ms);
    }
    if let Some(b) = cli.hash_block {
        cfg.hash_block = b;
    }
    Ok(cfg)
}

async fn daemon_command(cli: &Cli, paths: Paths, cmd: Option<&DaemonCmd>) -> Result<ExitCode> {
    match cmd {
        None | Some(DaemonCmd::Run) => {
            std::fs::create_dir_all(&paths.log_dir)
                .with_context(|| format!("creating {}", paths.log_dir.display()))?;
            let _log = ndm_daemon::logging::init(&paths.log_dir, cli.verbose)?;
            let engine = engine_config(cli, &paths)?;
            let torrent = torrent::net(&cli.torrent_net);
            let cfg = ndm_daemon::DaemonConfig {
                paths,
                engine,
                torrent,
                mesh: match cli.mesh_net.as_str() {
                    "off" => ndm_daemon::MeshNet::Off,
                    "loopback" => ndm_daemon::MeshNet::Loopback,
                    _ => ndm_daemon::MeshNet::Lan,
                },
            };
            if let Err(e) = ndm_daemon::run(cfg).await {
                // An auto-started daemon has no stderr: the log file is where its failure is found.
                tracing::error!("daemon failed: {e:#}");
                return Err(e);
            }
            Ok(ExitCode::SUCCESS)
        }
        Some(DaemonCmd::Install { no_start }) => {
            ndm_daemon::service::install(&service_spec(cli)?, !no_start)
                .context("installing the per-user service")?;
            println!("installed the per-user service (starts at login, restarts on failure)");
            Ok(ExitCode::SUCCESS)
        }
        Some(DaemonCmd::Uninstall) => {
            ndm_daemon::service::uninstall().context("removing the per-user service")?;
            println!("removed the per-user service");
            Ok(ExitCode::SUCCESS)
        }
        Some(DaemonCmd::Stop) => remote::stop(cli, &paths).await,
        Some(DaemonCmd::Status) => {
            use ndm_daemon::service::ServiceState;
            // A missing service manager (or Windows) is information, not a failure.
            match ndm_daemon::service::status() {
                Err(e) => println!("service: unavailable ({e})"),
                Ok(ServiceState::NotInstalled) => println!("service: not installed"),
                Ok(ServiceState::Running) => println!("service: running"),
                Ok(ServiceState::Stopped(why)) => println!(
                    "service: installed, not running{}",
                    why.map_or_else(String::new, |w| format!(" ({w})"))
                ),
            }
            remote::daemon_status(cli, &paths).await
        }
    }
}

fn service_spec(cli: &Cli) -> Result<ndm_daemon::service::ServiceSpec> {
    let exe = std::env::current_exe().context("locating the ndm executable")?;
    let start = ndm_install::start::how_to_start(&exe);
    let mut global_args: Vec<std::ffi::OsString> = start.args.iter().map(Into::into).collect();
    if let Some(home) = &cli.home {
        global_args.push("--home".into());
        global_args.push(absolute(home)?.into_os_string());
    }
    Ok(ndm_daemon::service::ServiceSpec {
        exe: start.program,
        global_args,
    })
}

/// The checksums on a receipt, if they were computed; `width` is the label column.
fn print_digests(r: &ndm_types::Receipt, width: usize) {
    for (label, hex) in [("sha256", &r.sha256), ("blake3", &r.blake3)] {
        if !hex.is_empty() {
            println!("{label:<width$}{hex}");
        }
    }
}

impl GetArgs {
    /// Which of the person's devices are to help.
    fn together(&self) -> Option<ndm_types::Together> {
        (self.all_devices || !self.with.is_empty()).then(|| ndm_types::Together {
            devices: (!self.with.is_empty()).then(|| self.with.clone()),
        })
    }
}

/// The job request described by `ndm get`'s arguments.
fn build_request(args: &GetArgs) -> Result<JobRequest> {
    let youtube = ndm_types::youtube_page(&args.url);
    let in_pieces = youtube.is_some() || ndm_view::video::is_playlist(&args.url);
    if youtube.is_some() && !(args.cookies.is_empty() && args.cookie_file.is_none()) {
        bail!("cookies do not go along to YouTube");
    }
    if (args.dry_run && !in_pieces) || !args.include.is_empty() || !args.exclude.is_empty() {
        bail!("--include, --exclude and --dry-run are for hf:// and gh:// addresses");
    }
    if args.height.is_some() && !in_pieces {
        bail!("--height is for videos in pieces (.m3u8 and .mpd addresses) and YouTube");
    }
    let mut req = match torrent::source(&args.url, args.select.as_deref(), &args.peers)? {
        Some(src) => JobRequest::to_dir(src, absolute(&args.output)?),
        None if in_pieces => {
            let height = args.height.unwrap_or(ndm_view::video::USUAL_HEIGHT);
            let source = Source::hls(
                youtube.as_ref().map_or(&args.url, |u| u.as_str()),
                Some(height),
            )?;
            JobRequest::to_dir(source, absolute(&args.output)?)
        }
        None => JobRequest::http_to_dir(&args.url, absolute(&args.output)?)?,
    };
    if args.cache_only {
        req.dest = Destination::CacheOnly;
    }
    for m in &args.mirrors {
        match (&req.source, Source::http(m)?) {
            (Source::Http { .. }, Source::Http { url }) => req.mirrors.push(url),
            _ => bail!("--mirror works with http and https downloads only"),
        }
    }
    for c in &args.cookies {
        for one in Cookies::from_header(c).iter() {
            req.cookies.push(one);
        }
    }
    if let Some(file) = &args.cookie_file {
        let text =
            std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        for one in Cookies::from_netscape(&text, now).iter() {
            req.cookies.push(one);
        }
    }
    req.policy.connections = args.connections;
    req.policy.hash = args.hash.then_some(true);
    req.policy.play_early = args.play_early;
    req.policy.together = args.together();
    if let Some(h) = &args.sha256 {
        req.expect = Some(Digest::new(HashAlgo::Sha256, h)?);
    }
    if let Some(h) = &args.blake3 {
        if req.expect.is_some() {
            bail!("give either --sha256 or --blake3, not both");
        }
        req.expect = Some(Digest::new(HashAlgo::Blake3, h)?);
    }
    Ok(req)
}

/// `ndm status [id]` without the daemon: read the database.
fn embedded_status(store: &Store, id: Option<&str>) -> Result<()> {
    match id {
        None => list(store),
        Some(prefix) => {
            let job = find_job(store, prefix)?;
            let url = job.request.source.display();
            println!("job     {}", job.id);
            println!("url     {url}");
            println!("state   {}", job.state.tag());
            if let JobState::Failed(e) = &job.state {
                println!("error   {e}");
            }
            if let Some(r) = store.get_receipt(job.id)? {
                println!("file    {}", r.path.display());
                println!("size    {}", progress::human_bytes(r.size));
                print_digests(&r, 8);
                for l in publisher::lines_of(&r) {
                    println!("{l}");
                }
            }
            Ok(())
        }
    }
}

async fn run(cli: Cli) -> Result<ExitCode> {
    let paths = resolve_paths(&cli)?;
    if let Command::Daemon { cmd } = &cli.command {
        return daemon_command(&cli, paths, cmd.as_ref()).await;
    }
    if let Command::NativeHost { cmd } = &cli.command {
        return native_host::command(&cli, paths, cmd).await;
    }
    if let Command::Update { cmd } = &cli.command {
        return update::command(&paths, cmd).await;
    }
    // Cache maintenance works on the files directly: it is embedded-only.
    let embedded_only = matches!(cli.command, Command::Cache { .. });
    if !cli.no_daemon && !embedded_only {
        return remote::run(&cli, &paths).await;
    }
    let store = Store::open(&paths.db).context("opening the job database")?;
    // Read-only commands never take the driver lock, so they work while a
    // download runs in another process.
    match &cli.command {
        Command::Devices { .. } | Command::Fetch { .. } | Command::List { all_devices: true } => {
            bail!("your other devices are reached through the daemon (drop --no-daemon)");
        }
        Command::Get(args) if args.device.is_some() || args.together().is_some() => {
            bail!("your other devices are reached through the daemon (drop --no-daemon)");
        }
        Command::List { .. } => {
            list(&store)?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::Status { id } => {
            embedded_status(&store, id.as_deref())?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::Info { id } => {
            embedded_status(&store, Some(id))?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::Verify { .. } => {
            bail!("verify needs the daemon (drop --no-daemon)");
        }
        Command::Pause { .. }
        | Command::Helpers { .. }
        | Command::Cancel { .. }
        | Command::Rm { .. }
        | Command::Limit { .. }
        | Command::Files { .. }
        | Command::Play { .. }
        | Command::StartNow { .. }
        | Command::Schedule { .. }
        | Command::Watch { .. } => {
            bail!(
                "pause, helpers, cancel, rm, limit, files, play, start-now, schedule and watch need the daemon (drop --no-daemon)"
            );
        }
        Command::Cache {
            action: CacheCmd::Ls,
        } => {
            for b in store.list_blobs()? {
                println!(
                    "{}  {:>10}  {}  {}",
                    &b.digest[..16],
                    progress::human_bytes(b.size),
                    if b.in_place { "in-place" } else { "cached  " },
                    b.path
                );
            }
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }
    let cfg = engine_config(&cli, &paths)?;
    // Taking the lock fails with a clear message if another `ndm` is running jobs.
    let engine = Engine::new(cfg, store.clone())?;
    engine.set_yt_dlp_updates(ndm_api::load_settings(&store).update_yt_dlp);
    torrent::install(&engine, &cli.torrent_net, &paths);
    match cli.command {
        Command::Get(args) => {
            if automation::from_get(&args)?.is_some() {
                bail!(
                    "--at, --in-window, --unmetered and --on-power need the daemon (drop --no-daemon)"
                );
            }
            if ndm_sources::Spec::parse(&args.url).is_some() {
                bail!("hf:// and gh:// addresses need the daemon (drop --no-daemon)");
            }
            let req = build_request(&args)?;
            if args.dry_run {
                bail!("listing a video's qualities needs the daemon (drop --no-daemon)");
            }
            let force = args.force;
            let job = engine.submit_checked(&req, force).await?;
            if job.state == JobState::Done
                && let Some(r) = store.get_receipt(job.id)?
            {
                println!("already downloaded: {}", r.path.display());
                print_digests(&r, 7);
                return Ok(ExitCode::SUCCESS);
            }
            run_one(&engine, job.id).await
        }
        Command::Cache { action } => {
            let cas = engine
                .cache()
                .context("the cache is disabled (--no-cache)")?;
            match action {
                CacheCmd::Ls => unreachable!("handled above"),
                CacheCmd::Gc { max_size } => {
                    let r = cas.gc(max_size)?;
                    println!(
                        "evicted {} blob(s), freed {}; dropped {} stale index row(s); removed {} orphan file(s)",
                        r.evicted,
                        progress::human_bytes(r.freed),
                        r.dropped_stale,
                        r.orphans_removed
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::List { .. }
        | Command::Devices { .. }
        | Command::Fetch { .. }
        | Command::Daemon { .. }
        | Command::NativeHost { .. }
        | Command::Mcp { .. }
        | Command::Agent { .. }
        | Command::Update { .. }
        | Command::Status { .. }
        | Command::Info { .. }
        | Command::Verify { .. }
        | Command::Pause { .. }
        | Command::Helpers { .. }
        | Command::Rm { .. }
        | Command::Limit { .. }
        | Command::Files { .. }
        | Command::Play { .. }
        | Command::StartNow { .. }
        | Command::Schedule { .. }
        | Command::Watch { .. }
        | Command::Cancel { .. } => unreachable!("handled above"),
        Command::Resume {
            id: Some(prefix), ..
        } => {
            let job = find_job(&store, &prefix)?;
            if matches!(job.state, JobState::Failed(_) | JobState::Cancelled) {
                store.set_state(job.id, &JobState::Queued)?;
            }
            run_one(&engine, job.id).await
        }
        Command::Resume { id: None, .. } => run_queue(&engine, &store).await,
    }
}

/// Resume everything resumable, a few jobs at a time (`EngineConfig::max_concurrent_jobs`).
async fn run_queue(engine: &Engine, store: &Store) -> Result<ExitCode> {
    if store.resumable_jobs()?.is_empty() {
        println!("nothing to resume");
        return Ok(ExitCode::SUCCESS);
    }
    let cancel = CancellationToken::new();
    let ctrl_c = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel.cancel();
            }
        })
    };
    let observer: QueueObserver =
        std::sync::Arc::new(|id, _rx| eprintln!("starting {}", short(id)));
    let results = engine.run_queue(cancel, Some(observer)).await?;
    ctrl_c.abort();
    let mut worst = ExitCode::SUCCESS;
    for (id, outcome) in results {
        match outcome {
            Ok(JobOutcome::Done(r)) => println!("{}  done  {}", short(id), r.path.display()),
            Ok(JobOutcome::Paused) => {
                println!("{}  paused", short(id));
                worst = ExitCode::from(130);
            }
            Ok(JobOutcome::Waiting(why)) => {
                println!("{}  waiting ({why})", short(id));
                worst = ExitCode::FAILURE;
            }
            Ok(JobOutcome::Failed(e)) => {
                println!("{}  failed: {e}", short(id));
                worst = ExitCode::FAILURE;
            }
            Err(e) => {
                println!("{}  error: {e}", short(id));
                worst = ExitCode::FAILURE;
            }
        }
    }
    Ok(worst)
}

fn absolute(p: &Path) -> Result<PathBuf> {
    std::path::absolute(p).with_context(|| format!("resolving {}", p.display()))
}

/// Run one job with a progress line; Ctrl-C pauses it cleanly.
async fn run_one(engine: &Engine, id: JobId) -> Result<ExitCode> {
    let cancel = CancellationToken::new();
    let (tx, rx) = watch::channel(Progress::default());
    let printer = tokio::spawn(progress::print_loop(rx));
    let ctrl_c = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel.cancel();
            }
        })
    };
    let outcome = engine.run_job(id, cancel, tx).await;
    ctrl_c.abort();
    printer.abort();
    eprintln!();
    match outcome? {
        JobOutcome::Done(r) => {
            println!("{}", r.path.display());
            println!("size   {}", progress::human_bytes(r.size));
            print_digests(&r, 7);
            if r.from_cache {
                println!("served from the local cache (no download)");
            }
            if r.verified == Some(true) {
                println!("verified against the expected digest");
            }
            Ok(ExitCode::SUCCESS)
        }
        JobOutcome::Paused => {
            eprintln!("paused; run `ndm resume {}` to continue", short(id));
            Ok(ExitCode::from(130))
        }
        JobOutcome::Waiting(why) => {
            eprintln!(
                "waiting: {why}; run `ndm resume {}` once resolved",
                short(id)
            );
            Ok(ExitCode::FAILURE)
        }
        JobOutcome::Failed(e) => {
            eprintln!("failed: {e}");
            Ok(ExitCode::FAILURE)
        }
    }
}

fn short(id: JobId) -> String {
    id.to_string().chars().take(8).collect()
}

fn find_job(store: &Store, prefix: &str) -> Result<JobRecord> {
    let matches: Vec<_> = store
        .list_jobs()?
        .into_iter()
        .filter(|j| j.id.to_string().starts_with(prefix))
        .collect();
    match matches.len() {
        0 => bail!("no job matches {prefix:?}"),
        1 => Ok(matches.into_iter().next().context("job vanished")?),
        n => bail!("{prefix:?} is ambiguous ({n} jobs match)"),
    }
}

fn list(store: &Store) -> Result<()> {
    let jobs = store.list_jobs()?;
    if jobs.is_empty() {
        println!("no jobs");
        return Ok(());
    }
    println!("{:<8}  {:<13}  {:>10}  TARGET", "ID", "STATE", "SIZE");
    for j in jobs {
        let url = j.request.source.display();
        let receipt = store.get_receipt(j.id)?;
        let (size, target) = match (&receipt, &j.resolved) {
            (Some(r), _) => (Some(r.size), r.path.display().to_string()),
            (None, Some(res)) => (res.size, res.filename.clone()),
            (None, None) => (None, url.to_string()),
        };
        let state = match &j.state {
            JobState::Failed(e) => format!("failed ({:?})", e.class).to_lowercase(),
            s => s.tag().to_string(),
        };
        println!(
            "{:<8}  {:<13}  {:>10}  {}",
            short(j.id),
            state,
            size.map_or_else(|| "?".into(), progress::human_bytes),
            target
        );
    }
    Ok(())
}
