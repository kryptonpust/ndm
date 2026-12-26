//! YouTube videos, as a child module of `engine`: desktop only, and only through
//! `yt-dlp`, of which NDM keeps its own ([`crate::ytdlp`]) unless the person turned that
//! off or named one. Nothing else has to be there.
//!
//! `yt-dlp` first describes the video (*resolving*), then fetches picture and sound
//! into a work folder beside the part file (*transferring*). NDM joins the two itself
//! ([`ndm_hls::join_files`]), so only streams are chosen that it can join ([`Streams`]).
//! The finished file becomes the part file by a rename, so a part file that exists is
//! whole; from there on the job is one like any other. Pausing ends the program, and
//! it goes on from what is in the work folder.

use std::process::{Output, Stdio};
use std::time::Duration;

use ndm_hls::JoinError;
use ndm_types::{HlsInfo, HlsProblem, HlsQuality};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::{Child, Command};

use super::*;
use crate::transfer::PartProgress;
use crate::ytdlp::{self, Keeper};

/// How long describing a video may take.
const LOOK_TIME: Duration = Duration::from_secs(120);
/// How often a change of the speed limits is looked for.
const LIMIT_POLL: Duration = Duration::from_secs(1);
/// The description of the video, in the work folder.
const INFO: &str = "info.json";
/// The finished video, there.
const WHOLE: &str = "whole.mp4";
/// What the progress lines start with.
const MARK: &str = "NDM-PROGRESS";

/// What the message about a refusal starts with.
const REFUSED: &str = "YouTube refused this";
/// What the folders start with into which `yt-dlp` unpacks itself.
pub(crate) const RUNNING: &str = ".run-";

/// Ends a program and all it has started, when dropped before it was let go.
struct Tree {
    pid: Option<u32>,
    /// `yt-dlp` unpacks itself at every start, and leaves that behind when it is killed.
    _temp: tempfile::TempDir,
}

impl Tree {
    /// End it now, and wait until it is gone.
    async fn stop(mut self, mut child: Child) {
        self.kill();
        let _ = child.wait().await;
    }

    fn kill(&mut self) {
        let Some(pid) = self.pid.take() else { return };
        #[cfg(unix)]
        let mut end = {
            let mut c = std::process::Command::new("kill");
            c.args(["-KILL", "--", &format!("-{pid}")]);
            c
        };
        #[cfg(not(unix))]
        let mut end = {
            let mut c = std::process::Command::new("taskkill");
            c.args(["/T", "/F", "/PID", &pid.to_string()]);
            no_window(&mut c);
            c
        };
        let _ = end
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(windows)]
fn no_window(c: &mut std::process::Command) {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    c.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(any(windows, unix)))]
fn no_window(_: &mut std::process::Command) {}

/// Where programs are looked for: the `PATH`, without what belongs to NDM's own
/// package, and the usual places that a program started from a menu is not told of.
fn places() -> Vec<PathBuf> {
    let own = std::env::var_os("APPDIR").map(PathBuf::from);
    let mut out: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    out.retain(|p| p.is_absolute() && own.as_ref().is_none_or(|o| !p.starts_with(o)));
    #[cfg(unix)]
    {
        out.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
        if let Some(home) = std::env::var_os("HOME") {
            out.push(Path::new(&home).join(".local/bin"));
        }
    }
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            out.push(Path::new(&local).join("Microsoft/WinGet/Links"));
        }
        if let Some(home) = std::env::var_os("USERPROFILE") {
            out.push(Path::new(&home).join("scoop/shims"));
        }
    }
    out
}

fn find(name: &str, places: &[PathBuf]) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    places.iter().map(|p| p.join(&file)).find(|p| p.is_file())
}

/// A start of `program` (a `yt-dlp`) that has nothing of NDM's own package, and no window.
/// It unpacks itself into `temp`.
pub(crate) fn command(program: &Path, temp: Option<&Path>) -> std::process::Command {
    let mut c = std::process::Command::new(program);
    c.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The AppImage's own libraries are not for other programs.
    if std::env::var_os("APPDIR").is_some() {
        for name in ["LD_LIBRARY_PATH", "LD_PRELOAD", "PYTHONHOME", "PYTHONPATH"] {
            c.env_remove(name);
        }
    }
    if let Some(temp) = temp {
        for name in ["TMPDIR", "TEMP", "TMP"] {
            c.env(name, temp);
        }
    }
    #[cfg(windows)]
    no_window(&mut c);
    c
}

/// There is no `yt-dlp`, and NDM may not fetch one.
const MISSING: &str = "YouTube videos need the program yt-dlp, which was not found on this \
     computer. Let NDM get it (the switch is in Settings), or install it, then try again";

/// `yt-dlp`, found.
struct Tools {
    yt_dlp: PathBuf,
    path: std::ffi::OsString,
    /// Where `yt-dlp` may unpack itself.
    temp: PathBuf,
}

impl Tools {
    fn new(yt_dlp: PathBuf, places: &[PathBuf], keeper: Option<&Keeper>) -> Result<Self, String> {
        let kept = keeper.filter(|k| yt_dlp.starts_with(k.dir()));
        Ok(Self {
            path: std::env::join_paths(places).map_err(|e| e.to_string())?,
            temp: kept.map_or_else(std::env::temp_dir, |k| k.dir().to_owned()),
            yt_dlp,
        })
    }

    /// Start `yt-dlp`, apart from the person's own settings for it.
    fn start(&self, args: &[String], dir: Option<&Path>) -> Result<(Child, Tree), String> {
        let temp = tempfile::Builder::new()
            .prefix(RUNNING)
            .tempdir_in(&self.temp)
            .map_err(|e| format!("cannot write {}: {e}", self.temp.display()))?;
        let mut c = command(&self.yt_dlp, Some(temp.path()));
        c.args(["--ignore-config", "--no-playlist", "--encoding", "utf-8"])
            .args(args)
            .env("PATH", &self.path);
        if let Some(dir) = dir {
            c.current_dir(dir);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            c.process_group(0);
        }
        let child = Command::from(c)
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", self.yt_dlp.display()))?;
        let tree = Tree {
            pid: child.id(),
            _temp: temp,
        };
        Ok((child, tree))
    }

    async fn output(&self, args: &[String]) -> Result<Output, String> {
        let (child, mut tree) = self.start(args, None)?;
        let done = tokio::time::timeout(LOOK_TIME, child.wait_with_output()).await;
        let out = done
            .map_err(|_| "yt-dlp did not answer in time".to_owned())?
            .map_err(|e| e.to_string())?;
        tree.pid = None;
        Ok(out)
    }

    /// What the site says about the video, with the formats chosen for `height`.
    async fn look(&self, url: &Url, height: Option<u32>) -> Result<Value, String> {
        let mut args = order(height);
        args.extend(["--dump-single-json".into(), "--".into(), url.to_string()]);
        // The site's scripts need one of these; yt-dlp itself only looks for deno.
        // Versions before that option do without.
        let mut with: Vec<String> = ["node", "bun", "quickjs"]
            .iter()
            .flat_map(|r| ["--js-runtimes".to_owned(), (*r).to_owned()])
            .collect();
        with.extend(args.iter().cloned());
        let mut out = self.output(&with).await?;
        if !out.status.success() && text(&out.stderr).contains("no such option") {
            out = self.output(&args).await?;
        }
        if !out.status.success() {
            return Err(reason(&text(&out.stderr)));
        }
        serde_json::from_slice(&out.stdout)
            .map_err(|_| "yt-dlp gave an answer NDM does not understand".to_owned())
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Has `yt-dlp` list the streams from the worst to the best one: the picture no higher
/// than `height`, or else the smallest there is; of that, forms that every player knows.
/// (`res` is the shorter side, as in "1080p".)
fn order(height: Option<u32>) -> Vec<String> {
    let res = height.map_or_else(|| "res".to_owned(), |h| format!("res:{h}"));
    [
        // Which of them NDM takes it says itself ([`Streams`]).
        "--format",
        "bv*+ba/b",
        "--format-sort",
        &format!("lang,{res},fps,proto,vcodec:h264,channels:2,acodec:aac"),
    ]
    .map(str::to_owned)
    .into()
}

/// `yt-dlp`'s last error, without what is meant for its own users.
fn reason(stderr: &str) -> String {
    let line = stderr
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("ERROR: "));
    let Some(line) = line else {
        return "yt-dlp failed without saying why".into();
    };
    // `[youtube] <id>: This video is private`
    let said = match line.strip_prefix('[').and_then(|l| l.split_once("] ")) {
        Some((_, rest)) => rest.split_once(": ").map_or(rest, |(_, why)| why),
        None => line,
    };
    let said = said.split("; please report this issue").next();
    let said: String = said.unwrap_or_default().chars().take(300).collect();
    let said = said.trim();
    // The site turns away older versions, and addresses that many people share.
    let refused = ["HTTP Error 403", "page needs to be reloaded", "not a bot"];
    if refused.iter().any(|r| said.contains(r)) {
        let said = said.split(". Use --").next().unwrap_or(said);
        return format!(
            "{REFUSED}. Often a VPN is the reason: turn it off and try again. If you use a \
             yt-dlp of your own, it may be too old ({said})"
        );
    }
    format!("{said} (yt-dlp)")
}

/// May a newer `yt-dlp` do better?
fn refused(why: &str) -> bool {
    why.starts_with(REFUSED)
}

fn number(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_f64().filter(|n| *n >= 0.0).map(|n| n as u64))
}

fn size_of(format: &Value) -> Option<u64> {
    number(&format["filesize"]).or_else(|| number(&format["filesize_approx"]))
}

fn has(format: &Value, codec: &str) -> bool {
    format[codec].as_str().is_some_and(|c| c != "none")
}

/// The streams of a video that NDM can make one file of, in the order of [`order`].
struct Streams<'a> {
    /// With only a picture, or with sound too if there are no others.
    pictures: Vec<&'a Value>,
    /// The sound to go with them.
    sound: Option<&'a Value>,
}

impl<'a> Streams<'a> {
    fn of(video: &'a Value) -> Self {
        let all = video["formats"].as_array().map_or(&[][..], Vec::as_slice);
        // The id becomes an argument and part of a file name.
        let named = |f: &&Value| {
            let id = f["format_id"].as_str().unwrap_or_default();
            let plain = |c: char| c.is_ascii_alphanumeric() || "-_".contains(c);
            id.starts_with(|c: char| c.is_ascii_alphanumeric()) && id.chars().all(plain)
        };
        let text = |f: &Value, key: &str| f[key].as_str().unwrap_or_default().to_owned();
        // One file. In pieces, the site has the same codecs as MPEG-TS, which cannot be
        // joined, except for VP9; that is the only one for the highest qualities of some.
        let file = |f: &Value| text(f, "protocol").starts_with("http");
        let vp9 = |f: &Value| text(f, "vcodec").starts_with("vp09");
        let mp4 = |f: &&Value| text(f, "ext") == "mp4" && (file(f) || vp9(f));
        let (video, audio) = (|f: &Value| has(f, "vcodec"), |f: &Value| has(f, "acodec"));

        let usable = || all.iter().filter(named);
        let sound = usable().rfind(|f| audio(f) && !video(f) && text(f, "ext") == "m4a" && file(f));
        let mut pictures: Vec<_> = usable()
            .filter(mp4)
            .filter(|f| video(f) && !audio(f))
            .collect();
        let silent = !all.iter().any(audio);
        if pictures.is_empty() || (sound.is_none() && !silent) {
            pictures = usable()
                .filter(mp4)
                .filter(|f| video(f) && audio(f))
                .collect();
            return Self {
                pictures,
                sound: None,
            };
        }
        Self { pictures, sound }
    }

    /// The best picture, and its sound.
    fn best(&self) -> Vec<&'a Value> {
        let picture = self.pictures.last().copied();
        picture.map_or_else(Vec::new, |p| [p].into_iter().chain(self.sound).collect())
    }
}

/// The qualities, best first.
fn info_of(video: &Value) -> HlsInfo {
    let streams = Streams::of(video);
    let sound = streams.sound.and_then(size_of).unwrap_or(0);
    let mut qualities: Vec<HlsQuality> = Vec::new();
    for f in &streams.pictures {
        let (Some(w), Some(h)) = (number(&f["width"]), number(&f["height"])) else {
            continue;
        };
        let Ok(short) = u32::try_from(w.min(h)) else {
            continue;
        };
        let size = size_of(f).map(|s| s + sound);
        match qualities.iter_mut().find(|q| q.height == Some(short)) {
            // The last one is the one that is taken.
            Some(q) => q.estimated_bytes = size.or(q.estimated_bytes),
            None => qualities.push(HlsQuality {
                height: Some(short),
                width: None,
                bandwidth: None,
                estimated_bytes: size,
            }),
        }
    }
    qualities.sort_by_key(|q| std::cmp::Reverse(q.height));
    let live = matches!(
        video["live_status"].as_str(),
        Some("is_live" | "is_upcoming" | "post_live")
    );
    if qualities.is_empty() {
        qualities.push(HlsQuality {
            height: None,
            width: None,
            bandwidth: None,
            estimated_bytes: None,
        });
    }
    HlsInfo {
        title: video["title"].as_str().map(str::to_owned),
        qualities,
        seconds: number(&video["duration"]).unwrap_or(0),
        problem: live.then_some(HlsProblem::Live),
    }
}

/// How far each of the files is that make up the video.
struct Files(Vec<Part>);

struct Part {
    format: String,
    /// Its name in the work folder.
    name: String,
    done: u64,
    size: Option<u64>,
}

impl Files {
    /// With what an earlier run has left in `work`.
    fn new(video: &Value, work: &Path) -> Self {
        let part = |f: &Value| {
            let format = f["format_id"].as_str().unwrap_or_default().to_owned();
            let ext = f["ext"].as_str().unwrap_or_default();
            let name = format!("video.f{format}.{ext}");
            let there = [name.clone(), format!("{name}.part")];
            Part {
                done: there
                    .iter()
                    .find_map(|n| std::fs::metadata(work.join(n)).ok())
                    .map_or(0, |m| m.len()),
                size: size_of(f),
                format,
                name,
            }
        };
        Self(Streams::of(video).best().into_iter().map(part).collect())
    }

    /// What `yt-dlp` is told to fetch.
    fn formats(&self) -> String {
        let ids: Vec<_> = self.0.iter().map(|p| p.format.as_str()).collect();
        ids.join(",")
    }

    /// Make [`WHOLE`] of them.
    fn join(&self, work: &Path, stop: &CancellationToken) -> Result<(), JoinError> {
        let whole = work.join(WHOLE);
        let [picture, sound] = self.0.as_slice() else {
            let only = self.0.first().map_or(WHOLE, |p| p.name.as_str());
            return Ok(std::fs::rename(work.join(only), whole)?);
        };
        let open = |p: &Part| File::open(work.join(&p.name)).map(std::io::BufReader::new);
        let mut out = std::io::BufWriter::with_capacity(1 << 20, File::create(whole)?);
        ndm_hls::join_files(&mut open(picture)?, &mut open(sound)?, &mut out, || {
            stop.is_cancelled()
        })
    }

    /// Take in one progress line; `false` when it is something else.
    fn read(&mut self, line: &str) -> bool {
        let mut words = line.split_whitespace();
        if words.next() != Some(MARK) {
            return false;
        }
        let mut next = || words.next().unwrap_or_default().to_owned();
        let (format, done, total) = (next(), next(), next());
        let number = |s: &str| s.parse::<f64>().ok().map(|n| n as u64);
        if let Some(p) = self.0.iter_mut().find(|p| p.format == format)
            && let Some(done) = number(&done)
        {
            p.done = done;
            p.size = number(&total).or(p.size);
        }
        true
    }

    fn done(&self) -> u64 {
        self.0.iter().map(|p| p.done).sum()
    }

    fn total(&self) -> Option<u64> {
        let sizes: Option<u64> = self.0.iter().map(|p| p.size).sum();
        sizes.filter(|&s| s > 0).map(|s| s.max(self.done()))
    }
}

/// How one run of `yt-dlp` ended.
enum Ended {
    Whole,
    /// Another speed limit is to be used from here on.
    Again,
    Paused,
    Failed(String),
}

impl Engine {
    /// Fetch `yt-dlp` and keep it up to date (the daemon's `update_yt_dlp`). When this is
    /// off, the person's own is used first.
    pub fn set_yt_dlp_updates(&self, on: bool) {
        if let Some(k) = &self.inner.yt_dlp {
            k.set_on(on);
        }
    }

    /// The programs to use now. May fetch `yt-dlp`, when there is none that would do.
    async fn youtube_tools(&self) -> Result<Tools, String> {
        let Some(cfg) = &self.inner.cfg.youtube else {
            return Err("YouTube videos are not available here".into());
        };
        let places = places();
        if let Some(given) = &cfg.program {
            return Tools::new(given.clone(), &places, None);
        }
        let own = find("yt-dlp", &places);
        let keeper = self.inner.yt_dlp.as_ref();
        let program = match keeper {
            Some(k) if k.is_on() => match k.installed().await {
                Some(kept) => {
                    if k.due() {
                        drop(k.update()); // for the next time
                    }
                    kept
                }
                None => Self::first_yt_dlp(k, own).await?,
            },
            Some(k) => match own {
                Some(own) => own,
                None => k.installed().await.ok_or(MISSING)?,
            },
            None => own.ok_or(MISSING)?,
        };
        Tools::new(program, &places, keeper.map(Arc::as_ref))
    }

    /// There is no copy of NDM's yet: the person's own if it is recent, and else a new one.
    async fn first_yt_dlp(k: &Arc<Keeper>, own: Option<PathBuf>) -> Result<PathBuf, String> {
        if let Some(own) = &own {
            let version = ytdlp::version_of(own, None).await;
            if version.is_ok_and(|v| ytdlp::is_recent(&v)) {
                if k.due() {
                    drop(k.update());
                }
                return Ok(own.clone());
            }
            if k.just_tried() {
                return Ok(own.clone());
            }
        }
        let fetched = k.update().await.unwrap_or_else(|e| Err(e.to_string()));
        fetched.or_else(|why| own.ok_or(why))
    }

    /// Another `yt-dlp` than `tools`, once the site has refused that one.
    async fn newer_youtube_tools(&self, tools: &Tools) -> Option<Tools> {
        let given = self.inner.cfg.youtube.as_ref()?.program.is_some();
        let k = self.inner.yt_dlp.as_ref().filter(|k| !given && k.is_on())?;
        if k.just_tried() {
            return None;
        }
        let program = k.update().await.ok()?.ok()?;
        (program != tools.yt_dlp)
            .then(|| Tools::new(program, &places(), Some(k)).ok())
            .flatten()
    }

    async fn look_youtube(
        &self,
        page: &Url,
        height: Option<u32>,
    ) -> Result<(Tools, Value), String> {
        let tools = self.youtube_tools().await?;
        match tools.look(page, height).await {
            Ok(video) => Ok((tools, video)),
            Err(why) if refused(&why) => {
                let tools = self.newer_youtube_tools(&tools).await.ok_or(why)?;
                let video = tools.look(page, height).await?;
                Ok((tools, video))
            }
            Err(why) => Err(why),
        }
    }

    pub(super) async fn inspect_youtube(&self, page: &Url) -> Result<HlsInfo, EngineError> {
        let looked = self.look_youtube(page, None).await;
        let (_, video) = looked.map_err(EngineError::Video)?;
        Ok(info_of(&video))
    }

    /// The lower of the job's and the common speed limit.
    fn youtube_limit(&self, job: &LiveLimit) -> Option<u64> {
        [job.get(), self.inner.global_bw.get()]
            .into_iter()
            .flatten()
            .min()
    }

    pub(super) async fn run_youtube_job(
        &self,
        record: JobRecord,
        page: Url,
        height: Option<u32>,
        cancel: CancellationToken,
        progress: watch::Sender<Progress>,
    ) -> Result<JobOutcome, EngineError> {
        let (id, store) = (record.id, &self.inner.store);
        let request = &record.request;
        let mut resolved = record.resolved.clone();
        let fail = |resolved: Option<&Resolved>, class, message: String| {
            self.fail(id, &record, resolved, JobError::new(class, message))
        };
        if matches!(request.dest, Destination::CacheOnly) && self.inner.cas.is_none() {
            let why = "a cache-only job needs a configured cache";
            return fail(None, ErrorClass::Permanent, why.into());
        }
        store.set_state(id, &JobState::Resolving)?;
        progress.send_modify(|p| p.phase = "resolving");
        let job_bw = Arc::new(LiveLimit::new(
            store.get_job(id)?.request.policy.max_bytes_per_sec,
        ));
        plock(&self.inner.job_limits).insert(id, Arc::clone(&job_bw));
        let _limit_guard = JobLimitGuard {
            inner: Arc::clone(&self.inner),
            id,
        };

        // Stopped between the last rename and the end: only the rest is to be done.
        if let Some(r) = &resolved
            && let Ok(m) = std::fs::metadata(&r.part_path)
        {
            let (r, size, restarts) = (r.clone(), m.len(), r.restarts);
            return self
                .finish_hls(record, r, size, restarts, 0, cancel, progress)
                .await;
        }

        // Nothing is lost when these fail: a later try goes on with what is there.
        let looked = tokio::select! {
            biased;
            () = cancel.cancelled() => return self.pause(id),
            v = self.look_youtube(&page, height) => v,
        };
        let (mut tools, video) = match looked {
            Ok(v) => v,
            Err(why) => return fail(resolved.as_ref(), ErrorClass::Local, why),
        };
        let info = info_of(&video);
        if info.problem.is_some() {
            let why = "this is a live broadcast; NDM can save it once it has ended";
            return fail(resolved.as_ref(), ErrorClass::Permanent, why.into());
        }
        if Streams::of(&video).pictures.is_empty() {
            let why = "YouTube has this video only in forms that NDM cannot put together";
            return fail(resolved.as_ref(), ErrorClass::Permanent, why.into());
        }
        let current = match resolved.take() {
            Some(r) => r,
            None => {
                let name = match &request.source {
                    Source::Hls { name, .. } => name.clone(),
                    _ => None,
                };
                let probe = Probe {
                    final_url: page.clone(),
                    size: None,
                    accepts_ranges: true,
                    validators: Validators::default(),
                    filename: hls::file_name(name.or(info.title).as_deref(), &page, "mp4"),
                    content_type: Some("video/mp4".into()),
                };
                let r = self.build_resolved(&record, &probe, 0, false, id);
                store.save_fresh_resolution(id, &r)?;
                r
            }
        };
        let work = youtube_work_dir(&current.part_path);
        let written = std::fs::create_dir_all(&work)
            .and_then(|()| std::fs::write(work.join(INFO), video.to_string()));
        match written {
            Err(e) if is_disk_full(&e) => return self.wait_for_space(id, &e.to_string()),
            Err(e) => {
                let why = format!("cannot write {}: {e}", work.display());
                return fail(Some(&current), ErrorClass::Local, why);
            }
            Ok(()) => {}
        }
        let mut files = Files::new(&video, &work);
        if let Some(e) = files.total().and_then(|t| too_large(request, t)) {
            return self.fail(id, &record, Some(&current), e);
        }

        store.set_state(id, &JobState::Transferring)?;
        let before = files.done();
        let mut renewed = false;
        loop {
            let limit = self.youtube_limit(&job_bw);
            let ended = self
                .fetch_youtube(
                    &tools, &work, limit, &job_bw, &mut files, &current, &cancel, &progress,
                )
                .await;
            // For the list, which shows a download that does not run by what is stored.
            let (done, total) = (files.done(), files.total());
            let segment = ndm_store::SegmentRecord {
                start: 0,
                end: total.unwrap_or(done),
                done,
            };
            // Refused before the first byte, there is nothing to store.
            let known = segment.end > 0;
            store.replace_segments(
                id,
                if known {
                    std::slice::from_ref(&segment)
                } else {
                    &[]
                },
            )?;
            match ended {
                Ended::Whole => break,
                Ended::Again => {}
                Ended::Paused => return self.pause(id),
                Ended::Failed(why) if why.contains("No space left") => {
                    return self.wait_for_space(id, &why);
                }
                Ended::Failed(why) => {
                    if renewed || !refused(&why) {
                        return fail(Some(&current), ErrorClass::Local, why);
                    }
                    // Once more, if there is a newer one.
                    renewed = true;
                    let again = async {
                        let tools = self.newer_youtube_tools(&tools).await?;
                        let video = tools.look(&page, height).await.ok()?;
                        std::fs::write(work.join(INFO), video.to_string()).ok()?;
                        Some((tools, Files::new(&video, &work)))
                    };
                    let again = tokio::select! {
                        biased;
                        () = cancel.cancelled() => return self.pause(id),
                        a = again => a,
                    };
                    match again {
                        Some(a) => (tools, files) = a,
                        None => return fail(Some(&current), ErrorClass::Local, why),
                    }
                }
            }
        }
        let fetched = files.done().saturating_sub(before);
        let (from, to, stop) = (work.clone(), current.part_path.clone(), cancel.clone());
        let joined = tokio::task::spawn_blocking(move || -> Result<u64, JoinError> {
            files.join(&from, &stop)?;
            std::fs::rename(from.join(WHOLE), &to)?;
            Ok(std::fs::metadata(&to)?.len())
        })
        .await
        .map_err(|e| EngineError::Video(format!("joining failed: {e}")))?;
        let size = match joined {
            Ok(size) => size,
            Err(JoinError::Stopped) => return self.pause(id),
            Err(JoinError::Io(e)) if is_disk_full(&e) => {
                let _ = std::fs::remove_file(work.join(WHOLE));
                return self.wait_for_space(id, &e.to_string());
            }
            Err(JoinError::Io(e)) => {
                let why = format!("cannot join picture and sound: {e}");
                return fail(Some(&current), ErrorClass::Local, why);
            }
            Err(JoinError::Video(e)) => {
                // Not to be gone on with: the next try fetches them anew.
                let _ = std::fs::remove_dir_all(&work);
                return fail(Some(&current), ErrorClass::Local, e.to_string());
            }
        };
        let _ = std::fs::remove_dir_all(&work);
        if let Some(e) = too_large(request, size) {
            return self.fail(id, &record, Some(&current), e);
        }
        let restarts = current.restarts;
        self.finish_hls(record, current, size, restarts, fetched, cancel, progress)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_youtube(
        &self,
        tools: &Tools,
        work: &Path,
        limit: Option<u64>,
        job_bw: &LiveLimit,
        files: &mut Files,
        current: &Resolved,
        cancel: &CancellationToken,
        progress: &watch::Sender<Progress>,
    ) -> Ended {
        let template = format!(
            "download:{MARK} %(info.format_id)s %(progress.downloaded_bytes)s \
             %(progress.total_bytes,progress.total_bytes_estimate)s"
        );
        let mut args: Vec<String> = [
            "--load-info-json",
            INFO,
            "--format",
            &files.formats(),
            "--output",
            "video.f%(format_id)s.%(ext)s",
            "--continue",
            "--no-mtime",
            // Would need another program; the join does without.
            "--fixup",
            "never",
            "--newline",
            "--progress",
            "--progress-template",
            &template,
        ]
        .map(str::to_owned)
        .into();
        if let Some(limit) = limit {
            args.extend(["--limit-rate".to_owned(), limit.max(1).to_string()]);
        }
        let (mut child, mut tree) = match tools.start(&args, Some(work)) {
            Ok(c) => c,
            Err(why) => return Ended::Failed(why),
        };
        let (Some(out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) else {
            return Ended::Failed("yt-dlp cannot be read".into());
        };
        let errors = tokio::spawn(async move {
            let mut all = Vec::new();
            let _ = err.read_to_end(&mut all).await;
            text(&all)
        });
        let mut lines = BufReader::new(out).lines();
        let mut poll = tokio::time::interval(LIMIT_POLL);
        let report = |files: &Files| {
            let (done, total) = (files.done(), files.total());
            progress.send_modify(|p| {
                p.filename.clone_from(&current.filename);
                p.bytes_done = done;
                p.total = total;
                p.phase = "transferring";
                p.parts = total.map_or_else(Vec::new, |end| {
                    vec![PartProgress {
                        start: 0,
                        end,
                        done,
                        active: done < end,
                    }]
                });
            });
        };
        report(files);
        let stopped = loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break Some(Ended::Paused),
                _ = poll.tick() => {
                    if self.youtube_limit(job_bw) != limit {
                        break Some(Ended::Again);
                    }
                }
                line = lines.next_line() => match line {
                    Ok(Some(l)) => {
                        if files.read(&l) {
                            report(files);
                        }
                    }
                    Ok(None) => break None,
                    // Not text: nothing of ours.
                    Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {}
                    Err(e) => break Some(Ended::Failed(e.to_string())),
                },
            }
        };
        if let Some(ended) = stopped {
            tree.stop(child).await;
            return ended;
        }
        let status = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                tree.stop(child).await;
                return Ended::Paused;
            }
            s = child.wait() => s,
        };
        tree.pid = None;
        match status {
            Ok(s) if s.success() => Ended::Whole,
            Ok(_) => Ended::Failed(reason(&errors.await.unwrap_or_default())),
            Err(e) => Ended::Failed(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn stream(id: &str, ext: &str, proto: &str, v: &str, a: &str, short: u32, size: u32) -> Value {
        json!({"format_id": id, "ext": ext, "protocol": proto, "vcodec": v, "acodec": a,
            "width": short, "height": short * 16 / 9, "filesize": size})
    }

    #[test]
    fn only_streams_that_can_be_joined_are_taken() {
        let best = |all: &[Value]| {
            let v = json!({"formats": all});
            let ids = Streams::of(&v).best();
            ids.iter()
                .map(|f| f["format_id"].as_str().unwrap_or_default().to_owned())
                .collect::<Vec<_>>()
        };
        let whole = stream("18", "mp4", "https", "avc1", "mp4a", 360, 1);
        let sound = stream("140-drc", "m4a", "https", "none", "mp4a", 0, 1);
        let opus = stream("251", "webm", "https", "none", "opus", 0, 1);
        let small = stream("137", "mp4", "https", "avc1", "none", 1080, 1);
        let ts = stream("312", "mp4", "m3u8_native", "avc1", "none", 1080, 1);
        let vp9 = stream("628", "mp4", "m3u8_native", "vp09.00", "none", 2160, 1);
        let webm = stream("315", "webm", "https", "vp9", "none", 2160, 1);
        let all = [&whole, &sound, &opus, &small, &ts, &vp9, &webm].map(Clone::clone);
        assert_eq!(best(&all), ["628", "140-drc"]);
        assert_eq!(best(&all[..5]), ["137", "140-drc"]);
        // Sound that cannot be joined: better a small one with sound than none.
        assert_eq!(best(&[whole, opus, small.clone()]), ["18"]);
        // A video without any sound.
        assert_eq!(best(&[small]), ["137"]);
        assert!(best(&[ts, webm]).is_empty());
        let odd = stream("--exec", "mp4", "https", "avc1", "none", 1080, 1);
        assert!(best(&[odd]).is_empty());
    }

    #[test]
    fn qualities_are_named_by_the_shorter_side() {
        let v = json!({"title": "A", "duration": 19.4, "live_status": "not_live", "formats": [
            stream("140", "m4a", "https", "none", "mp4a", 0, 10),
            stream("251", "webm", "https", "none", "opus", 0, 90),
            stream("134", "mp4", "https", "avc1", "none", 360, 40),
            stream("399", "mp4", "https", "av01", "none", 1080, 80),
            stream("137", "mp4", "https", "avc1", "none", 1080, 100),
            stream("248", "webm", "https", "vp9", "none", 1080, 70),
            stream("sb0", "mhtml", "mhtml", "none", "none", 27, 1),
        ]});
        let i = info_of(&v);
        let seen: Vec<_> = i
            .qualities
            .iter()
            .map(|q| (q.height, q.estimated_bytes))
            .collect();
        assert_eq!(seen, [(Some(1080), Some(110)), (Some(360), Some(50))]);
        assert_eq!((i.seconds, i.problem), (19, None));
        let live = info_of(&json!({"live_status": "is_live"}));
        assert_eq!(live.problem, Some(HlsProblem::Live));
    }

    #[test]
    fn progress_counts_picture_and_sound_together() {
        let v = json!({"formats": [
            stream("140", "m4a", "https", "none", "mp4a", 0, 20),
            stream("137", "mp4", "https", "avc1", "none", 1080, 100),
        ]});
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("video.f137.mp4.part"), [0; 30]).expect("part");
        let mut f = Files::new(&v, dir.path());
        assert_eq!((f.done(), f.total()), (30, Some(120)));
        assert_eq!(f.formats(), "137,140");
        assert!(f.read("NDM-PROGRESS 137 100 100"));
        assert!(f.read("NDM-PROGRESS 140 5 NA"));
        assert_eq!((f.done(), f.total()), (105, Some(120)));
        assert!(!f.read("[Merger] Merging formats"));
    }

    #[test]
    fn the_height_is_a_limit() {
        assert!(order(Some(720)).join(" ").contains("lang,res:720,fps"));
        assert!(!order(None).join(" ").contains("res:"));
    }

    #[test]
    fn errors_are_told_without_the_advice_for_yt_dlp_users() {
        assert_eq!(
            reason("WARNING: old\nERROR: [youtube] jNQXAC9IVRw: Private video\n"),
            "Private video (yt-dlp)"
        );
        assert!(reason("").contains("without saying why"));
        let old = reason("ERROR: unable to download video data: HTTP Error 403: Forbidden");
        assert!(old.contains("VPN") && old.contains("403"), "{old}");
        let bot = reason("ERROR: [youtube] x: Sign in to confirm you are not a bot. Use --cookies");
        assert!(
            bot.contains("not a bot)") && !bot.contains("--cookies"),
            "{bot}"
        );
    }

    /// A site that turns away the first version, with what each version is asked.
    #[cfg(unix)]
    async fn refused_once(dir: &Path, look: &str) -> (crate::ytdlp::testing::Releases, Engine) {
        let r = crate::ytdlp::testing::Releases::start().await;
        let k = r.keeper(dir);
        r.release("2026.01.01", 2000, look);
        k.update().await.expect("task").expect("first");
        let new = "case \"$*\" in *--dump-single-json*) echo '{\"title\":\"T\",\"formats\":[{\"format_id\":\"18\",\"ext\":\"mp4\",\"protocol\":\"https\",\"vcodec\":\"a\",\"acodec\":\"a\"}]}';; \
                   *) printf new >video.f18.mp4;; esac";
        r.release("2026.02.02", 3000, new);
        let store = Store::open(&dir.join("ndm.db")).expect("store");
        let cfg = EngineConfig {
            no_proxy: true,
            youtube: Some(crate::YouTubeConfig::default()),
            ..EngineConfig::default()
        };
        let mut engine = Engine::new(cfg, store).expect("engine");
        // As if the program had been started again since.
        Arc::get_mut(&mut engine.inner).expect("alone").yt_dlp = Some(r.keeper(dir));
        (r, engine)
    }

    #[cfg(unix)]
    const PAGE: &str = "https://www.youtube.com/watch?v=jNQXAC9IVRw";

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refusal_brings_the_new_version_and_one_more_try() {
        let d = tempfile::tempdir().expect("dir");
        let no = "echo 'ERROR: [youtube] x: HTTP Error 403: Forbidden' >&2; exit 1";
        let (r, engine) = refused_once(d.path(), no).await;
        let page: Url = PAGE.parse().expect("url");
        r.asked();
        // Turned off, nothing is fetched. (The person's own, if any, comes first then.)
        engine.set_yt_dlp_updates(false);
        let tools = engine.youtube_tools().await.expect("tools");
        assert!(engine.newer_youtube_tools(&tools).await.is_none());
        assert!(r.asked().is_empty());
        engine.set_yt_dlp_updates(true);
        let info = engine.inspect_youtube(&page).await.expect("info");
        assert_eq!(info.title.as_deref(), Some("T"));
        // The next one is used at once.
        r.asked();
        engine.inspect_youtube(&page).await.expect("info");
        assert!(r.asked().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_download_that_is_refused_goes_on_with_the_new_version() {
        let d = tempfile::tempdir().expect("dir");
        let half = "case \"$*\" in *--dump-single-json*) echo '{\"title\":\"T\",\"formats\":[{\"format_id\":\"18\",\"ext\":\"mp4\",\"protocol\":\"https\",\"vcodec\":\"a\",\"acodec\":\"a\"}]}';; \
                    *) echo 'ERROR: unable to download video data: HTTP Error 403: Forbidden' >&2; exit 1;; esac";
        let (_r, engine) = refused_once(d.path(), half).await;
        let source = Source::hls(PAGE, None).expect("source");
        let req = JobRequest::to_dir(source, d.path().join("out"));
        let id = engine.submit(&req, false).expect("submit").id;
        let (tx, _rx) = watch::channel(Progress::default());
        let done = engine.run_job(id, CancellationToken::new(), tx).await;
        let JobOutcome::Done(receipt) = done.expect("run") else {
            panic!("not done");
        };
        assert_eq!(std::fs::read(&receipt.path).expect("file"), b"new");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn what_yt_dlp_unpacks_goes_when_it_is_killed() {
        let d = tempfile::tempdir().expect("dir");
        let r = crate::ytdlp::testing::Releases::start().await;
        let k = r.keeper(d.path());
        r.release(
            "2026.01.01",
            2000,
            "mkdir \"$TMPDIR/_MEI1\"; echo x >\"$TMPDIR/_MEI1/lib\"; echo up; sleep 300",
        );
        let p = k.update().await.expect("task").expect("first");
        let tools = Tools::new(p, &places(), Some(&k)).expect("tools");
        let running = || {
            let all = std::fs::read_dir(k.dir()).expect("dir").flatten();
            all.filter(|e| e.file_name().to_string_lossy().starts_with(RUNNING))
                .count()
        };
        let (mut child, tree) = tools.start(&[], None).expect("start");
        let out = child.stdout.take().expect("out");
        let up = BufReader::new(out).lines().next_line().await;
        assert_eq!(up.expect("line").as_deref(), Some("up"));
        assert_eq!(running(), 1);
        tree.stop(child).await;
        assert_eq!(running(), 0);
    }
}
