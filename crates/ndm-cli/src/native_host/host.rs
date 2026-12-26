//! The native messaging host: reads requests from the browser, answers them
//! through the daemon's local API, and relays job changes back.
//!
//! Standard output belongs to the protocol. Nothing in this module (or the
//! crates it calls) may print there; diagnostics go to standard error and
//! never contain cookies, URLs' query strings or headers.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use clap::ValueEnum;
use ndm_client::{
    AutoStart, Client, ClientConfig, ClientError, DeleteMode, Event, JobView, Paths, StreamItem,
};
use ndm_proto::InspectVideoRequest;
use ndm_types::{ClientScope, ErrorClass, JobId, JobRequest, JobState};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

use super::extension;
use super::frame::{self, FrameError, MAX_IN, MAX_OUT};
use super::install::{self, Browser};
use super::request::{self, AddMsg};
use super::summary;

/// Version of the message protocol between extension and host. Bump on an
/// incompatible change; the extension refuses a host that is older than it needs.
pub const PROTOCOL: u32 = 1;

/// How often changed rows are sent to the browser while subscribed (4 Hz).
const TICK: Duration = Duration::from_millis(250);
/// Rows per pushed message and per `list` reply, at most.
const MAX_ROWS_PUSH: usize = 40;
const DEFAULT_LIST: usize = 30;
const MAX_LIST: usize = 100;
/// How long `add` waits to see what the server answers NDM, well under the extension's 30 s.
const CHECK_WAIT: Duration = Duration::from_secs(10);
const CHECK_EVERY: Duration = Duration::from_millis(100);

/// What the host needs to reach the daemon and the desktop app.
pub struct Ctx {
    /// Socket, token file, ...
    pub paths: Paths,
    /// How to start the daemon when it is not running (`None` in tests).
    pub autostart: Option<AutoStart>,
    /// `--home` the desktop app should use, if any (for `open_app`).
    pub home: Option<PathBuf>,
    /// Where the desktop app is looked for first (default: next to this program).
    pub app: Option<PathBuf>,
    /// NDM's data directory, to note which browser's extension was heard from.
    pub data: Option<PathBuf>,
    client: Mutex<Option<Client>>,
}

impl Ctx {
    /// A context with no connection yet.
    pub fn new(
        paths: Paths,
        autostart: Option<AutoStart>,
        home: Option<PathBuf>,
        app: Option<PathBuf>,
        data: Option<PathBuf>,
    ) -> Self {
        Self {
            paths,
            autostart,
            home,
            app,
            data,
            client: Mutex::new(None),
        }
    }

    fn token_file(&self) -> PathBuf {
        self.paths.token_file.with_file_name("browser-token")
    }

    fn config(&self) -> ClientConfig {
        let mut cfg = ClientConfig::new(&self.paths);
        if let Some(a) = &self.autostart {
            cfg = cfg.with_autostart(a.clone());
        }
        cfg
    }

    /// A connected client with the `browser` token (minted on first use).
    async fn client(&self) -> Result<Client, ClientError> {
        let mut slot = self.client.lock().await;
        if let Some(c) = slot.as_ref() {
            return Ok(c.clone());
        }
        let c = self.connect().await?;
        *slot = Some(c.clone());
        Ok(c)
    }

    async fn forget(&self) {
        *self.client.lock().await = None;
    }

    async fn connect(&self) -> Result<Client, ClientError> {
        let file = self.token_file();
        if let Ok(saved) = std::fs::read_to_string(&file) {
            let c = Client::connect(self.config().with_token(saved.trim())).await?;
            match c.settings().await {
                Ok(_) => return Ok(c),
                Err(ClientError::Api { status: 401, .. }) => {
                    tracing::info!("the saved browser token was revoked; asking for a new one");
                }
                Err(e) => return Err(e),
            }
        }
        // The bootstrap token (a `ui` token) is only used to ask for our own.
        let boot = Client::connect(self.config()).await?;
        let made = boot
            .create_token("browser extension", ClientScope::Browser)
            .await?;
        write_private(&file, made.token.as_bytes())?;
        Client::connect(self.config().with_token(made.token)).await
    }
}

/// Write `data` to `path` readable by the owner only.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

/// Where the browser's messages end up.
#[derive(Clone)]
struct Out(std_mpsc::Sender<Value>);

impl Out {
    fn send(&self, v: Value) {
        let _ = self.0.send(v);
    }
}

fn spawn_writer<W: Write + Send + 'static>(mut w: W) -> (Out, std::thread::JoinHandle<()>) {
    let (tx, rx) = std_mpsc::channel::<Value>();
    let h = std::thread::spawn(move || {
        while let Ok(v) = rx.recv() {
            let mut bytes = serde_json::to_vec(&v).unwrap_or_default();
            if bytes.len() > MAX_OUT {
                let id = v.get("id").cloned().unwrap_or(Value::Null);
                bytes = serde_json::to_vec(&err_value(
                    &id,
                    "reply_too_large",
                    "The answer was too big to send to the browser.",
                ))
                .unwrap_or_default();
            }
            if let Err(e) = frame::write_frame(&mut w, &bytes, MAX_OUT) {
                tracing::warn!("cannot write to the browser: {e}");
                break;
            }
        }
    });
    (Out(tx), h)
}

enum Incoming {
    Frame(Vec<u8>),
    TooLarge(u64),
    Cut,
    Failed(String),
    Eof,
}

fn spawn_reader<R: Read + Send + 'static>(mut r: R) -> mpsc::Receiver<Incoming> {
    let (tx, rx) = mpsc::channel(8);
    std::thread::spawn(move || {
        loop {
            let item = match frame::read_frame(&mut r, MAX_IN) {
                Ok(Some(b)) => Incoming::Frame(b),
                Ok(None) => Incoming::Eof,
                Err(FrameError::TooLarge { len, .. }) => Incoming::TooLarge(len),
                Err(FrameError::Truncated) => Incoming::Cut,
                Err(FrameError::Io(e)) => Incoming::Failed(e.to_string()),
            };
            let last = !matches!(item, Incoming::Frame(_));
            if tx.blocking_send(item).is_err() || last {
                break;
            }
        }
    });
    rx
}

fn err_value(id: &Value, code: &str, message: &str) -> Value {
    json!({"id": id, "ok": false, "error": {"code": code, "message": message}})
}

fn client_error(e: &ClientError) -> (&'static str, String) {
    match e {
        ClientError::NotRunning(_)
        | ClientError::Io(_)
        | ClientError::AutoStart(_)
        | ClientError::Token(_) => (
            "daemon_unavailable",
            "NDM isn't running and couldn't be started.".to_owned(),
        ),
        ClientError::VersionMismatch { .. } => ("version_mismatch", e.to_string()),
        ClientError::Api { status: 404, .. } => ("not_found", e.to_string()),
        ClientError::Api { status: 409, .. } => ("conflict", e.to_string()),
        ClientError::Api {
            status: 401 | 403, ..
        } => ("forbidden", e.to_string()),
        _ => ("daemon_error", e.to_string()),
    }
}

/// How `serve` ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// The browser closed the pipe between messages.
    Closed,
    /// The stream broke (oversized or cut-off message, I/O error).
    Broken(String),
}

/// Run the host over `input`/`output` until the browser goes away.
pub async fn serve<R, W>(input: R, output: W, ctx: Arc<Ctx>) -> Ended
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let (out, writer) = spawn_writer(output);
    let mut rx = spawn_reader(input);
    let stop = CancellationToken::new();
    let mut subscribed = false;
    let ended = loop {
        let Some(item) = rx.recv().await else {
            break Ended::Closed;
        };
        match item {
            Incoming::Eof => break Ended::Closed,
            Incoming::TooLarge(len) => {
                out.send(err_value(
                    &Value::Null,
                    "message_too_large",
                    "The browser sent a message that is too large.",
                ));
                break Ended::Broken(format!("a message of {len} bytes is over the limit"));
            }
            Incoming::Cut => break Ended::Broken("the message was cut off".into()),
            Incoming::Failed(e) => break Ended::Broken(e),
            Incoming::Frame(bytes) => {
                let msg: Value = match serde_json::from_slice(&bytes) {
                    Ok(v) => v,
                    Err(_) => {
                        out.send(err_value(
                            &Value::Null,
                            "bad_message",
                            "That was not valid JSON.",
                        ));
                        continue;
                    }
                };
                handle(&msg, &ctx, &out, &stop, &mut subscribed).await;
            }
        }
    };
    stop.cancel();
    drop(out);
    let _ = tokio::task::spawn_blocking(move || writer.join()).await;
    ended
}

async fn handle(msg: &Value, ctx: &Arc<Ctx>, out: &Out, stop: &CancellationToken, sub: &mut bool) {
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let Some(kind) = msg.get("type").and_then(Value::as_str) else {
        out.send(err_value(&id, "bad_message", "The message has no type."));
        return;
    };
    let result = match kind {
        "hello" => {
            heard_from(msg, ctx);
            Ok(hello(ctx).await)
        }
        // At the browser's start: only that the extension is there. NDM isn't started for it.
        "here" => {
            heard_from(msg, ctx);
            if let Some(data) = &ctx.data {
                extension::refresh_folder(&extension::folder(data));
            }
            Ok(json!({"type": "here"}))
        }
        "add" => add(msg, ctx).await,
        "list" => list(msg, ctx).await,
        "job_action" => job_action(msg, ctx).await,
        "open_app" => open_app(ctx),
        "subscribe" => {
            if !*sub {
                *sub = true;
                tokio::spawn(relay(ctx.clone(), out.clone(), stop.child_token()));
            }
            Ok(json!({"type": "subscribed"}))
        }
        other => Err((
            "unknown_type",
            format!("This host does not know the message type {other:?}."),
        )),
    };
    match result {
        Ok(mut v) => {
            if let Value::Object(m) = &mut v {
                m.insert("id".into(), id);
                m.insert("ok".into(), Value::Bool(true));
            }
            out.send(v);
        }
        Err((code, message)) => out.send(err_value(&id, code, &message)),
    }
}

type Failure = (&'static str, String);

async fn daemon(ctx: &Ctx) -> Result<Client, Failure> {
    ctx.client().await.map_err(|e| client_error(&e))
}

async fn call_failed(ctx: &Ctx, e: &ClientError) -> Failure {
    if matches!(
        e,
        ClientError::Api { status: 401, .. } | ClientError::Io(_) | ClientError::NotRunning(_)
    ) {
        ctx.forget().await;
    }
    client_error(e)
}

/// Note that the extension of the browser it names reached NDM (Settings says "Connected").
fn heard_from(msg: &Value, ctx: &Ctx) {
    let browser = msg
        .get("browser")
        .and_then(Value::as_str)
        .and_then(|b| Browser::from_str(b, false).ok());
    if let (Some(b), Some(data)) = (browser, &ctx.data)
        && let Err(e) = install::note_heard(data, b)
    {
        tracing::warn!("couldn't note that the extension is connected: {e}");
    }
}

async fn hello(ctx: &Arc<Ctx>) -> Value {
    let daemon = match ctx.client().await {
        Ok(c) => {
            let v = c.daemon_version();
            json!({"ok": true, "api_version": v.api_version, "version": v.daemon_version})
        }
        Err(e) => {
            let (code, message) = client_error(&e);
            json!({"ok": false, "code": code, "message": message})
        }
    };
    json!({
        "type": "hello",
        "protocol": PROTOCOL,
        "host_version": env!("CARGO_PKG_VERSION"),
        "daemon": daemon,
    })
}

fn default_dir(settings_dir: Option<String>) -> PathBuf {
    if let Some(d) = settings_dir.filter(|d| !d.trim().is_empty()) {
        return PathBuf::from(d);
    }
    directories::UserDirs::new()
        .and_then(|d| d.download_dir().map(Path::to_path_buf))
        .or_else(|| directories::BaseDirs::new().map(|d| d.home_dir().join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("Downloads"))
}

async fn add(msg: &Value, ctx: &Arc<Ctx>) -> Result<Value, Failure> {
    let add: AddMsg = serde_json::from_value(msg.clone())
        .map_err(|e| ("bad_message", format!("The add message is not valid: {e}")))?;
    let client = daemon(ctx).await?;
    let settings = match client.settings().await {
        Ok(s) => s,
        Err(e) => return Err(call_failed(ctx, &e).await),
    };
    let built = request::build(&add, default_dir(settings.default_download_dir))
        .map_err(|r| (r.code, r.message))?;
    let in_pieces = built.request.source.is_hls();
    if in_pieces {
        can_take(ctx, &client, &built.request).await?;
    }
    let sub = match client.submit(&built.request, add.force).await {
        Ok(s) => s,
        Err(e) => return Err(call_failed(ctx, &e).await),
    };
    // The browser gives up its copy when we say yes. So when it has one (it says how
    // big or what kind), say yes only if NDM is not being given something else.
    let size = add.size.filter(|&n| n > 0);
    let mime = add.mime.as_deref().filter(|m| !m.is_empty());
    // The browser's copy of a video in pieces is only the list of them: nothing to compare.
    if !in_pieces
        && (size.is_some() || mime.is_some())
        && let Err(refused) = same_file(ctx, &client, sub.job.id, size, mime).await
    {
        // Only what this message made is undone: the job and the files it wrote.
        if sub.created
            && let Err(e) = client.delete_with(sub.job.id, DeleteMode::Permanent).await
        {
            tracing::warn!("cannot remove the refused download: {e}");
        }
        return Err(refused);
    }
    // "Get a new link": the failed download this one replaces leaves the list.
    // Only a download that failed for want of a working link may be replaced.
    let mut replaced = false;
    if let Some(old) = add.replaces.as_deref()
        && let Ok(old_id) = old.parse::<JobId>()
        && old_id != sub.job.id
        && let Ok(job) = client.get_job(old_id).await
        && matches!(&job.state, JobState::Failed(e) if e.class == ErrorClass::NeedsInput)
    {
        replaced = client
            .delete_with(old_id, DeleteMode::ListOnly)
            .await
            .is_ok();
    }
    Ok(json!({
        "type": "added",
        "created": sub.created,
        "job": summary::row(&sub.job),
        "cookies_sent": built.cookies_sent,
        "cookies_dropped": built.cookies_dropped,
        "replaced": replaced,
    }))
}

/// A protected or live video is refused here, in words, before anything is added.
async fn can_take(ctx: &Ctx, client: &Client, req: &JobRequest) -> Result<(), Failure> {
    let body = InspectVideoRequest {
        url: req.source.display(),
        headers: req.headers.clone(),
        cookies: req.cookies.clone(),
    };
    match client.inspect_video(&body).await {
        Ok(info) => match info.problem {
            Some(p) => {
                let strings = ndm_view::Strings::en_us();
                let why = ndm_view::video::problem_text(&strings, p);
                Err(("video_refused", why))
            }
            None => Ok(()),
        },
        Err(e) => Err(call_failed(ctx, &e).await),
    }
}

/// Wait until the server has answered NDM and compare. A download that has not got
/// that far in time (waiting its turn, a slow server) is taken as it is.
async fn same_file(
    ctx: &Ctx,
    client: &Client,
    id: JobId,
    size: Option<u64>,
    mime: Option<&str>,
) -> Result<(), Failure> {
    let end = tokio::time::Instant::now() + CHECK_WAIT;
    loop {
        let job = match client.get_job(id).await {
            Ok(j) => j,
            Err(e) => return Err(call_failed(ctx, &e).await),
        };
        if let Some(answer) = verdict(&job, size, mime) {
            return answer;
        }
        if tokio::time::Instant::now() >= end {
            return Ok(());
        }
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

/// `None` while nothing is known yet.
fn verdict(job: &JobView, size: Option<u64>, mime: Option<&str>) -> Option<Result<(), Failure>> {
    match &job.state {
        JobState::Failed(e) if e.class == ErrorClass::NeedsInput => {
            return Some(Err((
                "needs_login",
                "The site asks for a login that NDM does not have.".to_owned(),
            )));
        }
        JobState::Failed(_) => {
            return Some(Err((
                "download_failed",
                "NDM could not get this file from the site.".to_owned(),
            )));
        }
        JobState::Cancelled => {
            return Some(Err((
                "download_failed",
                "The download was cancelled in NDM.".to_owned(),
            )));
        }
        _ => {}
    }
    let resolved = job.resolved.as_ref()?;
    let theirs = job.receipt.as_ref().map(|r| r.size).or(resolved.size);
    let same = match (size, theirs) {
        (Some(a), Some(b)) => a == b,
        // No sizes to compare: a web page in place of a file is the usual login wall.
        _ => !is_page(resolved.content_type.as_deref()) || is_page(mime),
    };
    Some(if same {
        Ok(())
    } else {
        Err((
            "not_the_same_file",
            "The site gave NDM a different file from the one your browser is getting.".to_owned(),
        ))
    })
}

fn is_page(mime: Option<&str>) -> bool {
    mime.is_some_and(|m| {
        let m = m.to_ascii_lowercase();
        m.starts_with("text/html") || m.starts_with("application/xhtml")
    })
}

/// Rows that fit in one message (at most `limit`, then fewer until they do).
fn fit_rows(rows: Vec<Value>) -> Vec<Value> {
    let mut rows = rows;
    while serde_json::to_vec(&rows).map_or(0, |b| b.len()) > MAX_OUT * 9 / 10 && rows.len() > 1 {
        rows.truncate(rows.len() / 2);
    }
    rows
}

async fn list(msg: &Value, ctx: &Arc<Ctx>) -> Result<Value, Failure> {
    let limit = msg
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_LIST, |n| (n as usize).clamp(1, MAX_LIST));
    let client = daemon(ctx).await?;
    let jobs = match client.list_jobs().await {
        Ok(l) => l.jobs,
        Err(e) => return Err(call_failed(ctx, &e).await),
    };
    let total = jobs.len();
    let rows = fit_rows(jobs.iter().take(limit).map(summary::row).collect());
    Ok(json!({"type": "list", "total": total, "jobs": rows}))
}

async fn job_action(msg: &Value, ctx: &Arc<Ctx>) -> Result<Value, Failure> {
    let id = msg
        .get("job_id")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<JobId>().ok())
        .ok_or(("bad_message", "job_id is missing or not an id.".to_owned()))?;
    let client = daemon(ctx).await?;
    let done = match msg.get("action").and_then(Value::as_str) {
        Some("pause") => client.pause(id).await,
        Some("resume") => client.resume(id).await,
        Some("cancel") => client.cancel(id).await,
        _ => {
            return Err((
                "bad_message",
                "action must be pause, resume or cancel.".to_owned(),
            ));
        }
    };
    match done {
        Ok(job) => Ok(json!({"type": "job", "job": summary::row(&job)})),
        Err(e) => Err(call_failed(ctx, &e).await),
    }
}

fn open_app(ctx: &Arc<Ctx>) -> Result<Value, Failure> {
    let exe_name = if cfg!(windows) {
        "ndm-desktop.exe"
    } else {
        "ndm-desktop"
    };
    let beside = ctx.app.clone().or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join(exe_name)))
            .filter(|p| p.exists())
    });
    let mut cmd = std::process::Command::new(beside.unwrap_or_else(|| exe_name.into()));
    if let Some(h) = &ctx.home {
        cmd.env("NDM_HOME", h);
    }
    // The pipes to the browser must not leak into the app.
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(json!({"type": "app_opened"}))
        }
        Err(e) => {
            tracing::warn!("cannot start the desktop app: {e}");
            Err((
                "app_not_found",
                "The NDM app could not be opened. Is it installed?".to_owned(),
            ))
        }
    }
}

/// Follow the daemon's events and push changed rows to the browser at most
/// four times a second, until `stop` is cancelled.
async fn relay(ctx: Arc<Ctx>, out: Out, stop: CancellationToken) {
    let push_state = |state: &str| {
        out.send(json!({"type": "event", "event": "connection", "state": state}));
    };
    let mut jobs: HashMap<JobId, JobView> = HashMap::new();
    let mut dirty: Vec<JobId> = Vec::new();
    let mut gone: Vec<String> = Vec::new();
    let mut stream = None;
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if stream.is_none() {
            match ctx.client().await {
                Ok(c) => match c.list_jobs().await {
                    Ok(list) => {
                        // The popup shows the newest few; the rest arrive if they change.
                        dirty = list.jobs.iter().take(MAX_LIST).map(|j| j.id).collect();
                        jobs = list.jobs.into_iter().map(|j| (j.id, j)).collect();
                        stream = Some(c.events(Some((list.epoch, list.seq))));
                        push_state("connected");
                    }
                    Err(e) => {
                        let _ = call_failed(&ctx, &e).await;
                    }
                },
                Err(e) => tracing::debug!("relay: {e}"),
            }
            if stream.is_none() {
                push_state("disconnected");
                tokio::select! {
                    () = stop.cancelled() => return,
                    () = tokio::time::sleep(Duration::from_secs(2)) => continue,
                }
            }
        }
        let Some(s) = stream.as_mut() else { continue };
        tokio::select! {
            () = stop.cancelled() => return,
            _ = tick.tick() => {
                if !dirty.is_empty() || !gone.is_empty() {
                    let take = dirty.len().min(MAX_ROWS_PUSH);
                    let rows: Vec<Value> = dirty
                        .drain(..take)
                        .filter_map(|id| jobs.get(&id).map(summary::row))
                        .collect();
                    out.send(json!({
                        "type": "event", "event": "jobs",
                        "jobs": rows, "removed": std::mem::take(&mut gone),
                    }));
                }
            }
            item = s.next() => match item {
                Ok(StreamItem::Event(env)) => match env.event {
                    Event::JobAdded { job } | Event::JobChanged { job } => {
                        dirty.push(job.id);
                        jobs.insert(job.id, job);
                    }
                    Event::JobProgress { progress } => {
                        if let Some(j) = jobs.get_mut(&progress.job_id) {
                            j.progress = progress;
                            dirty.push(j.id);
                        }
                    }
                    Event::JobRemoved { id } => {
                        jobs.remove(&id);
                        gone.push(id.to_string());
                    }
                    Event::SettingsChanged { .. } | Event::AutomationChanged => {}
                },
                Ok(StreamItem::Connected { .. }) => push_state("connected"),
                Ok(StreamItem::Disconnected { .. }) => push_state("disconnected"),
                Ok(StreamItem::Resync { .. }) => stream = None,
                Err(e) => {
                    tracing::debug!("relay: event stream failed: {e}");
                    ctx.forget().await;
                    stream = None;
                }
            },
        }
        // one entry per job per tick
        let mut seen = HashSet::new();
        dirty.retain(|id| seen.insert(*id));
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::Mutex as StdMutex;

    use super::*;

    #[derive(Clone, Default)]
    struct Sink(Arc<StdMutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn framed(v: &Value) -> Vec<u8> {
        let body = serde_json::to_vec(v).expect("json");
        let mut out = (body.len() as u32).to_le_bytes().to_vec();
        out.extend(body);
        out
    }

    fn replies(sink: &Sink) -> Vec<Value> {
        let bytes = sink.0.lock().expect("lock").clone();
        let mut r = bytes.as_slice();
        let mut out = Vec::new();
        while let Some(b) = frame::read_frame(&mut r, MAX_OUT).expect("frame") {
            out.push(serde_json::from_slice(&b).expect("json"));
        }
        out
    }

    fn lonely_ctx() -> (tempfile::TempDir, Arc<Ctx>) {
        let dir = tempfile::tempdir().expect("tmp");
        let ctx = Ctx::new(
            Paths::in_home(dir.path()),
            None,
            None,
            None,
            Some(dir.path().to_path_buf()),
        );
        (dir, Arc::new(ctx))
    }

    #[tokio::test]
    async fn answers_without_a_daemon_and_keeps_going_after_bad_input() {
        let (_dir, ctx) = lonely_ctx();
        let mut input = framed(&json!({"id": 1, "type": "hello"}));
        input.extend(framed(&json!({"id": 2, "type": "list"})));
        input.extend(framed(&json!({"id": 3, "type": "nonsense"})));
        input.extend(framed(&json!({"id": 4})));
        input.extend(5u32.to_le_bytes());
        input.extend(b"{not}");
        input.extend(framed(&json!({"id": 6, "type": "add", "url": "ftp://x/y"})));
        let sink = Sink::default();
        let ended = serve(Cursor::new(input), sink.clone(), ctx).await;
        assert_eq!(ended, Ended::Closed);
        let r = replies(&sink);
        assert_eq!(r.len(), 6, "{r:?}");
        assert_eq!(r[0]["id"], 1);
        assert_eq!(r[0]["ok"], true, "hello answers even without a daemon");
        assert_eq!(r[0]["protocol"], PROTOCOL);
        assert_eq!(r[0]["daemon"]["ok"], false);
        assert_eq!(r[1]["error"]["code"], "daemon_unavailable");
        assert_eq!(r[2]["error"]["code"], "unknown_type");
        assert_eq!(r[3]["error"]["code"], "bad_message");
        assert_eq!(r[4]["error"]["code"], "bad_message");
        assert_eq!(r[4]["id"], Value::Null);
        assert_eq!(r[5]["id"], 6);
    }

    #[tokio::test]
    async fn the_browser_heard_from_is_noted_and_nothing_else_is() {
        let (dir, ctx) = lonely_ctx();
        let mut input = framed(&json!({"id": 1, "type": "hello"}));
        input.extend(framed(
            &json!({"id": 2, "type": "hello", "browser": "../../x"}),
        ));
        input.extend(framed(
            &json!({"id": 3, "type": "hello", "browser": "brave"}),
        ));
        let sink = Sink::default();
        serve(Cursor::new(input), sink.clone(), ctx).await;
        assert!(replies(&sink).iter().all(|r| r["ok"] == true));
        let noted: Vec<_> = std::fs::read_dir(dir.path().join("native-host"))
            .expect("dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(noted, ["heard-brave"]);
    }

    #[tokio::test]
    async fn an_oversized_message_is_answered_and_ends_the_session() {
        let (_dir, ctx) = lonely_ctx();
        let mut input = framed(&json!({"id": 1, "type": "hello"}));
        input.extend(((MAX_IN as u32) + 1).to_le_bytes());
        input.extend(framed(&json!({"id": 2, "type": "hello"})));
        let sink = Sink::default();
        let ended = serve(Cursor::new(input), sink.clone(), ctx).await;
        assert!(matches!(ended, Ended::Broken(_)));
        let r = replies(&sink);
        assert_eq!(r.len(), 2, "{r:?}");
        assert_eq!(r[1]["error"]["code"], "message_too_large");
    }

    #[tokio::test]
    async fn a_truncated_message_ends_the_session_quietly() {
        let (_dir, ctx) = lonely_ctx();
        let mut input = framed(&json!({"id": 1, "type": "hello"}));
        input.extend(100u32.to_le_bytes());
        input.extend(b"{\"id\":");
        let sink = Sink::default();
        let ended = serve(Cursor::new(input), sink.clone(), ctx).await;
        assert!(matches!(ended, Ended::Broken(_)));
        assert_eq!(replies(&sink).len(), 1);
    }

    #[test]
    fn rows_are_trimmed_to_fit_the_browser_limit() {
        let big = json!({"name": "x".repeat(10_000)});
        let rows = fit_rows(vec![big; 400]);
        assert!(serde_json::to_vec(&rows).expect("json").len() <= MAX_OUT);
        assert!(!rows.is_empty());
    }
}
