//! Playing a download that is still arriving.
//!
//! A media player gets an address on this computer, `http://127.0.0.1:PORT/SECRET/NAME`,
//! and reads it like any video on the web. Where bytes are missing the answer waits, and
//! the download is told to fetch from there first, so skipping ahead works too.
//!
//! A video in pieces (HLS, DASH) has no known size until it is finished, and is only
//! fetched from the front. See [`grow`] for how it is served meanwhile.
//!
//! The listener starts with the first link. Unlike the API it is a TCP port; it is
//! bound to the loopback address, and serves nothing but files a client with a token
//! asked a link for: the 128-bit secret in the path is what lets a player in, since
//! players cannot send a token. A link ends with the daemon, or when nothing has asked for
//! it in [`IDLE`].

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ndm_engine::{GrowingFile, LiveFile};
use ndm_proto::{JobView, PlayLink};
use ndm_torrent::FileReader;
use ndm_types::media::{by_path, is_playable, media_type};
use ndm_types::torrent::TorrentFile;
use ndm_types::{JobId, JobState};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::time::Instant;

use crate::service::{JobService, ServiceError};

/// Most bytes read at once.
const CHUNK: u64 = 256 * 1024;
/// How often a waiting reader looks again.
const LOOK: Duration = Duration::from_millis(50);
/// Give up on a player's request when nothing arrives for this long.
const PATIENCE: Duration = Duration::from_secs(120);
/// How long a request for a part that is yet to come is held.
const AHEAD: Duration = Duration::from_secs(30);
/// Links kept; the oldest go first.
const MAX_LINKS: usize = 64;
/// A link nothing has asked for in this long stops working. Long enough for a film left
/// paused over a night.
const IDLE: Duration = Duration::from_secs(12 * 60 * 60);

/// What a link stands for.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    job: JobId,
    /// Which file of a torrent.
    file: Option<u32>,
}

struct Link {
    secret: String,
    target: Target,
    /// When it was last given out or asked for.
    used: Instant,
}

/// The links given out, and the port once the listener runs.
#[derive(Default)]
pub(crate) struct Player {
    port: tokio::sync::OnceCell<u16>,
    links: Mutex<Vec<Link>>,
}

impl Player {
    /// The links still alive at `now`.
    fn links(&self, now: Instant) -> std::sync::MutexGuard<'_, Vec<Link>> {
        let mut links = self
            .links
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        links.retain(|l| now.saturating_duration_since(l.used) < IDLE);
        links
    }

    fn target(&self, secret: &str, now: Instant) -> Option<Target> {
        let mut links = self.links(now);
        let link = links.iter_mut().find(|l| l.secret == secret)?;
        link.used = now;
        Some(link.target)
    }

    /// The secret for `target`: the same one each time, so a player can go on.
    fn secret(&self, target: Target, now: Instant) -> io::Result<String> {
        let mut links = self.links(now);
        if let Some(l) = links.iter_mut().find(|l| l.target == target) {
            l.used = now;
            return Ok(l.secret.clone());
        }
        let mut raw = [0u8; 16];
        getrandom::fill(&mut raw).map_err(|e| io::Error::other(e.to_string()))?;
        let secret = hex::encode(raw);
        if links.len() >= MAX_LINKS {
            links.remove(0);
        }
        links.push(Link {
            secret: secret.clone(),
            target,
            used: now,
        });
        Ok(secret)
    }
}

/// A file as it can be read right now.
enum Origin {
    /// All of it is on disk.
    Disk(PathBuf),
    /// An HTTP download, readable as far as it is there.
    Live(LiveFile),
    /// A file of a running torrent; reading waits for the pieces and asks for them first.
    Swarm(Box<dyn FileReader>),
}

struct Opened {
    size: u64,
    bytes: Origin,
}

impl JobService {
    /// A link a media player can open. For a torrent `file` says which file; without it,
    /// the main one: marked to come first, or else the first of the large ones.
    pub async fn play(&self, id: JobId, file: Option<u32>) -> Result<PlayLink, ServiceError> {
        let conflict = |m: String| ServiceError::Conflict(m);
        let view = self.get(id)?;
        let (name, file) = if view.request.source.is_torrent() {
            let info = view.torrent.as_ref().ok_or_else(|| {
                conflict("the torrent's file list is not known yet; try again in a moment".into())
            })?;
            let mut files = info.files.iter().filter(|f| f.selected);
            let f = match file {
                Some(i) => files.find(|f| f.index == i),
                None => main_file(files.filter(|f| is_playable(&f.path)).collect()),
            }
            .ok_or_else(|| conflict("there is no such file in this download".into()))?;
            let name = f.path.rsplit('/').next().unwrap_or(&f.path).to_owned();
            (name, Some(f.index))
        } else {
            let name = view
                .receipt
                .as_ref()
                .and_then(|r| r.path.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .or_else(|| view.resolved.as_ref().map(|r| r.filename.clone()))
                .ok_or_else(|| conflict("the download has not started yet".into()))?;
            (name, None)
        };
        let kind = media_type(&name)
            .ok_or_else(|| conflict(format!("{name} is not a video or audio file")))?;
        let target = Target { job: id, file };
        // Playing asks for it: without this the front would come no sooner than the rest.
        let in_pieces = view.request.source.is_hls();
        if file.is_none()
            && !in_pieces
            && view.state != JobState::Done
            && !view.request.policy.play_early
        {
            self.set_play_early(id, true)?;
        }
        // Say now what a player could only show as an error.
        if !(in_pieces && view.state != JobState::Done) {
            self.open_target(target).await?;
        } else if ndm_types::youtube_page(&view.request.source.display()).is_some() {
            return Err(conflict(
                "a YouTube video can be played once it has finished downloading".into(),
            ));
        } else if self.engine().growing_file(id).is_none() {
            return Err(conflict(
                "a video in pieces can be played while it is downloading, from its first piece \
                 on, or once it has finished"
                    .into(),
            ));
        }
        let player = Arc::clone(self.player());
        let port = *player
            .port
            .get_or_try_init(|| self.clone().listen())
            .await
            .map_err(|e| ServiceError::Internal(format!("could not start playing: {e}")))?;
        let secret = player
            .secret(target, Instant::now())
            .map_err(|e| ServiceError::Internal(e.to_string()))?;
        Ok(PlayLink {
            url: format!("http://127.0.0.1:{port}/{secret}/{}", encode(&name)),
            name,
            media_type: kind.to_owned(),
        })
    }

    /// Fetch a video or audio file from the front, or no longer.
    pub fn set_play_early(&self, id: JobId, on: bool) -> Result<JobView, ServiceError> {
        let job = self.store().get_job(id)?;
        let conflict = |m: &str| Err(ServiceError::Conflict(m.into()));
        if job.request.source.is_torrent() {
            return conflict("the files of a torrent are always fetched from the front");
        }
        if job.state == JobState::Done {
            return conflict("the download has finished");
        }
        self.engine().set_play_early(id, on)?;
        self.emit_changed(id);
        self.get(id)
    }

    /// Let other devices help with a download that has begun, or no longer.
    pub fn set_helpers(
        &self,
        id: JobId,
        together: Option<ndm_types::Together>,
    ) -> Result<JobView, ServiceError> {
        let job = self.store().get_job(id)?;
        let conflict = |m: &str| Err(ServiceError::Conflict(m.into()));
        if job.state == JobState::Done {
            return conflict("the download has finished");
        }
        if matches!(job.request.source, ndm_types::Source::Hls { .. }) {
            return conflict("a video sent in pieces is downloaded by one device");
        }
        self.engine().set_helpers(id, together)?;
        self.emit_changed(id);
        self.get(id)
    }

    async fn listen(self) -> io::Result<u16> {
        let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = l.local_addr()?.port();
        let stop = self.stopping();
        let app = Router::new()
            .route("/{secret}/{name}", get(serve))
            .with_state(self);
        tokio::spawn(async move {
            // Dropped, not drained, at the end: a player may hold its connection for hours.
            tokio::select! {
                r = async { axum::serve(l, app).await } => {
                    if let Err(e) = r {
                        tracing::warn!(error = %e, "the player link server stopped");
                    }
                }
                () = stop.cancelled() => {}
            }
        });
        Ok(port)
    }

    async fn open_target(&self, t: Target) -> Result<Opened, ServiceError> {
        let conflict = |m: &str| ServiceError::Conflict(m.into());
        let gone = || conflict("the file is no longer where NDM saved it");
        let job = self.store().get_job(t.job)?;
        let done = job.state == JobState::Done;
        let on_disk = |path: PathBuf| {
            let size = std::fs::metadata(&path).ok()?.len();
            Some(Opened {
                size,
                bytes: Origin::Disk(path),
            })
        };
        let Some(index) = t.file else {
            if done {
                let r = self.store().get_receipt(t.job)?.ok_or_else(gone)?;
                return on_disk(r.path).ok_or_else(gone);
            }
            let live = self.engine().live_file(t.job).ok_or_else(|| {
                conflict(match &job.resolved {
                    Some(r) if !r.accepts_ranges => {
                        "this server cannot send parts of a file, so it can only be played once \
                         it has finished"
                    }
                    _ => {
                        "a download can only be played while it is running or once it has finished"
                    }
                })
            })?;
            return Ok(Opened {
                size: live.total(),
                bytes: Origin::Live(live),
            });
        };
        let state = self.store().get_torrent_state(t.job)?.ok_or_else(gone)?;
        let f = state
            .info
            .files
            .iter()
            .find(|f| f.index == index)
            .ok_or_else(gone)?;
        // Finished files keep their place, also when others are still to come.
        let receipt = self.store().get_receipt(t.job)?.and_then(|r| r.torrent);
        let finished = receipt
            .iter()
            .flat_map(|t| &t.files)
            .find(|r| r.index == index)
            .map(|r| PathBuf::from(&r.disk_path));
        if let Some(o) = finished.and_then(on_disk).filter(|o| o.size == f.size) {
            return Ok(o);
        }
        if done {
            return Err(gone());
        }
        let hash = &state.info.info_hash;
        match self.engine().torrent_file(hash, index).await {
            Ok(r) => Ok(Opened {
                size: f.size,
                bytes: Origin::Swarm(r),
            }),
            Err(e) => Err(ServiceError::Conflict(format!(
                "this file cannot be played while its download is not running ({e})"
            ))),
        }
    }

    /// Whether more of the file may still come.
    fn may_continue(&self, t: Target) -> bool {
        self.store().get_job(t.job).is_ok_and(|j| {
            !matches!(
                j.state,
                JobState::Failed(_) | JobState::Cancelled | JobState::Paused
            )
        })
    }
}

/// The file a person means by "play this torrent": not a sample or an extra, and of a
/// series the first episode.
fn main_file(mut files: Vec<&TorrentFile>) -> Option<&TorrentFile> {
    let largest = files.iter().map(|f| f.size).max()?;
    files.retain(|f| f.size >= largest / 2);
    files.sort_by(|a, b| {
        b.first
            .cmp(&a.first)
            .then_with(|| by_path(&a.path, &b.path))
    });
    files.first().copied()
}

async fn serve(
    State(svc): State<JobService>,
    Path((secret, name)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let Some(target) = svc.player().target(&secret, Instant::now()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let kind = media_type(&name).unwrap_or("application/octet-stream");
    // Only a video in pieces that is arriving has one.
    if let Some(file) = svc.engine().growing_file(target.job) {
        return grow(file, kind, &method, &headers).await;
    }
    let opened = match svc.open_target(target).await {
        Ok(o) => o,
        Err(e) => return (StatusCode::SERVICE_UNAVAILABLE, e.to_string()).into_response(),
    };
    let size = opened.size;
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|v| parse_range(v, size));
    let (from, to, partial) = match range {
        Some(Some((a, b))) => (a, b, true),
        Some(None) => {
            let total = format!("bytes */{size}");
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, total)],
            )
                .into_response();
        }
        None => (0, size, false),
    };
    let mut resp = Response::builder()
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_TYPE, HeaderValue::from_static(kind))
        .header(header::CONTENT_LENGTH, to - from)
        .header(header::CACHE_CONTROL, "no-store");
    if partial {
        resp = resp.status(StatusCode::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            format!("bytes {from}-{}/{size}", to - 1),
        );
    }
    let body = if method == Method::HEAD || from == to {
        Body::empty()
    } else {
        Body::from_stream(read(svc, target, opened, from, to))
    };
    resp.body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Which part of a file of unknown size a request asks for.
#[derive(Debug, PartialEq, Eq)]
enum Asked {
    /// All of it, as it comes.
    Follow,
    /// From a first byte to a last one, or to where the file ends by now.
    Part(u64, Option<u64>),
}

/// A `Range` that does not name its first byte (`bytes=-n`), or makes no sense, is
/// left aside, as HTTP allows. So is `bytes=0-`, which players send to get the whole
/// video: a part would end where the file happens to end now.
fn asked(range: Option<&str>) -> Asked {
    let part = || {
        let (a, b) = range?.trim().strip_prefix("bytes=")?.split_once('-')?;
        let from: u64 = a.trim().parse().ok()?;
        let last: Option<u64> = match b.trim() {
            "" => None,
            b => Some(b.parse().ok()?),
        };
        match last {
            None if from == 0 => None,
            Some(last) if last < from => None,
            _ => Some(Asked::Part(from, last)),
        }
    };
    part().unwrap_or(Asked::Follow)
}

/// Serve a file that is still growing.
///
/// Without a range (or with `bytes=0-`): 200 without a length, sent chunked, following
/// the file until the download finishes. With a range: 206 and `bytes a-b/*` with what
/// is there; a start that is not there yet is waited for, but not for long. A pause
/// or failure cuts the answer off, so that it cannot be taken for the whole video.
async fn grow(
    file: GrowingFile,
    kind: &'static str,
    method: &Method,
    headers: &HeaderMap,
) -> Response {
    let asked = asked(headers.get(header::RANGE).and_then(|v| v.to_str().ok()));
    let unavailable = |why: &'static str| (StatusCode::SERVICE_UNAVAILABLE, why).into_response();
    let mut resp = Response::builder()
        .header(header::CONTENT_TYPE, HeaderValue::from_static(kind))
        .header(header::CACHE_CONTROL, "no-store");
    // Opened now: the file may move to its final name at any time.
    let Ok(open) = tokio::fs::File::open(file.path()).await else {
        return unavailable("the file has just moved; try again");
    };
    let (from, to) = match asked {
        Asked::Follow => {
            // Not `bytes`: ffmpeg (and so mpv) would then jump ahead for what comes
            // next anyway, and take the part it gets for the rest of the video.
            resp = resp.header(header::ACCEPT_RANGES, "none");
            (0, None)
        }
        Asked::Part(from, last) => {
            let began = Instant::now();
            while file.end() <= from {
                if file.finished() {
                    let total = format!("bytes */{}", file.end());
                    return (
                        StatusCode::RANGE_NOT_SATISFIABLE,
                        [(header::CONTENT_RANGE, total)],
                    )
                        .into_response();
                }
                if file.stopped() {
                    return unavailable("the download stopped");
                }
                if began.elapsed() > AHEAD {
                    return unavailable("this part of the video has not arrived yet");
                }
                tokio::time::sleep(LOOK).await;
            }
            let to = last
                .map_or(u64::MAX, |l| l.saturating_add(1))
                .min(file.end());
            resp = resp
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::CONTENT_RANGE, format!("bytes {from}-{}/*", to - 1))
                .header(header::CONTENT_LENGTH, to - from);
            (from, Some(to))
        }
    };
    // A stream also for `HEAD`: an empty body would claim a length of zero.
    let body = Body::from_stream(follow(file, open, from, to));
    let body = match (method, to) {
        (&Method::HEAD, Some(_)) => Body::empty(),
        _ => body,
    };
    resp.body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// The bytes from `from` to `to` (none: to the end of the finished download).
fn follow(
    file: GrowingFile,
    mut open: tokio::fs::File,
    from: u64,
    to: Option<u64>,
) -> impl futures::Stream<Item = io::Result<Bytes>> {
    async_stream::stream! {
        let mut pos = from;
        let mut waiting_since = Instant::now();
        let whole = if let Err(e) = open.seek(io::SeekFrom::Start(pos)).await {
            yield Err(e);
            return;
        } else {
            loop {
                if to.is_some_and(|to| pos >= to) {
                    break true;
                }
                // Asked before the end: after `finished` the end does not move.
                let finished = file.finished();
                let there = file.end().min(to.unwrap_or(u64::MAX));
                if pos < there {
                    let mut buf = vec![0; usize::try_from(CHUNK.min(there - pos)).unwrap_or(1 << 16)];
                    let n = open.read(&mut buf).await;
                    // Asked after reading: a file begun anew is stopped first.
                    match n {
                        Ok(n) if n > 0 && !file.stopped() => {
                            buf.truncate(n);
                            pos += n as u64;
                            waiting_since = Instant::now();
                            yield Ok(Bytes::from(buf));
                        }
                        _ => break false,
                    }
                } else if finished {
                    break true;
                } else if file.stopped() || waiting_since.elapsed() > PATIENCE {
                    break false;
                } else {
                    tokio::time::sleep(LOOK).await;
                }
            }
        };
        if !whole {
            // Breaks the connection off, so the player does not take this for the end.
            yield Err(io::Error::other("the download stopped"));
        }
    }
}

/// `bytes=a-b`, `bytes=a-` or `bytes=-n` as `[from, to)`; `None` if it cannot be served.
fn parse_range(v: &str, size: u64) -> Option<(u64, u64)> {
    let (a, b) = v.trim().strip_prefix("bytes=")?.split_once('-')?;
    let (from, to) = match (a.trim(), b.trim()) {
        ("", n) => (size.saturating_sub(n.parse().ok()?), size),
        (a, "") => (a.parse().ok()?, size),
        (a, b) => (a.parse().ok()?, b.parse::<u64>().ok()?.saturating_add(1)),
    };
    let to = to.min(size);
    (from < to).then_some((from, to))
}

/// The bytes `[from, to)`, waiting for those that are not there yet. The download may
/// finish, move its file or start over meanwhile: then the file is opened anew.
fn read(
    svc: JobService,
    target: Target,
    opened: Opened,
    from: u64,
    to: u64,
) -> impl futures::Stream<Item = io::Result<Bytes>> {
    async_stream::stream! {
        let size = opened.size;
        let mut src = Some(opened);
        let mut pos = from;
        let mut waiting_since = Instant::now();
        while pos < to {
            let opened = match src.as_mut() {
                Some(o) => o,
                None => match svc.open_target(target).await {
                    // Another size is another file.
                    Ok(o) if o.size == size => src.insert(o),
                    Ok(_) => break,
                    Err(_) if svc.may_continue(target) && waiting_since.elapsed() < PATIENCE => {
                        tokio::time::sleep(LOOK * 4).await;
                        continue;
                    }
                    Err(_) => break,
                },
            };
            match step(&svc, target, &mut opened.bytes, pos, to).await {
                Ok(Some(b)) if !b.is_empty() => {
                    pos += b.len() as u64;
                    waiting_since = Instant::now();
                    yield Ok(b);
                }
                Ok(Some(_)) | Err(_) => {
                    // Moved, finished or taken away: look again.
                    src = None;
                    tokio::time::sleep(LOOK).await;
                }
                Ok(None) => tokio::time::sleep(LOOK).await,
            }
            if waiting_since.elapsed() > PATIENCE {
                break;
            }
        }
        if pos < to {
            // Ends the connection short of the promised length, so the player knows.
            yield Err(io::Error::other("the download stopped"));
        }
    }
}

/// Read some bytes at `pos`. `None`: not there yet. Empty: this source has ended.
async fn step(
    svc: &JobService,
    target: Target,
    bytes: &mut Origin,
    pos: u64,
    to: u64,
) -> io::Result<Option<Bytes>> {
    let len = CHUNK.min(to - pos);
    match bytes {
        Origin::Disk(path) => read_at(path.clone(), pos, len).await.map(Some),
        Origin::Live(live) => {
            let there = live.available(pos).saturating_sub(pos).min(len);
            if there > 0 {
                return read_at(live.path().to_owned(), pos, there).await.map(Some);
            }
            if svc.engine().live_file(target.job).is_none() {
                return Ok(Some(Bytes::new()));
            }
            live.prefer(pos);
            Ok(None)
        }
        Origin::Swarm(r) => {
            if r.stream_position().await? != pos {
                r.seek(io::SeekFrom::Start(pos)).await?;
            }
            let mut buf = vec![0; usize::try_from(len).unwrap_or(1 << 16)];
            // Waits for the piece. Look up now and then: the torrent may have ended.
            match tokio::time::timeout(Duration::from_secs(5), r.read(&mut buf)).await {
                Ok(n) => {
                    buf.truncate(n?);
                    Ok(Some(buf.into()))
                }
                Err(_) if svc.may_continue(target) => Ok(None),
                Err(_) => Ok(Some(Bytes::new())),
            }
        }
    }
}

async fn read_at(path: PathBuf, pos: u64, len: u64) -> io::Result<Bytes> {
    tokio::task::spawn_blocking(move || {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(path)?;
        f.seek(SeekFrom::Start(pos))?;
        let mut buf = Vec::new();
        f.take(len).read_to_end(&mut buf)?;
        Ok(buf.into())
    })
    .await
    .map_err(io::Error::other)?
}

/// `name` as one path segment of a URL.
fn encode(name: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_left_alone_stops_working() {
        let p = Player::default();
        let t = Target {
            job: JobId::new(),
            file: None,
        };
        let now = Instant::now();
        let secret = p.secret(t, now).expect("secret");
        let later = now + IDLE - Duration::from_secs(1);
        assert!(p.target(&secret, later).is_some());
        // Asking for it counts as use.
        assert!(p.target(&secret, later + IDLE / 2).is_some());
        let much = later + IDLE / 2 + IDLE;
        assert!(p.target(&secret, much).is_none());
        assert_ne!(p.secret(t, much).expect("new"), secret);
    }

    #[test]
    fn ranges_of_a_growing_file() {
        for whole in [
            None,
            Some("bytes=0-"),
            Some("bytes=-5"),
            Some("bytes=4-2"),
            Some("bytes=x-"),
            Some("items=1-"),
        ] {
            assert_eq!(asked(whole), Asked::Follow, "{whole:?}");
        }
        assert_eq!(asked(Some("bytes=0-1")), Asked::Part(0, Some(1)));
        assert_eq!(asked(Some("bytes=7-")), Asked::Part(7, None));
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-", 10), Some((0, 10)));
        assert_eq!(parse_range("bytes=2-4", 10), Some((2, 5)));
        assert_eq!(parse_range("bytes=2-400", 10), Some((2, 10)));
        assert_eq!(parse_range("bytes=-3", 10), Some((7, 10)));
        assert_eq!(parse_range("bytes=-30", 10), Some((0, 10)));
        for bad in [
            "bytes=10-",
            "bytes=5-4",
            "items=0-1",
            "bytes=x-",
            "bytes=-",
            "bytes=-0",
        ] {
            assert_eq!(parse_range(bad, 10), None, "{bad}");
        }
        assert_eq!(
            parse_range(&format!("bytes=0-{}", u64::MAX), 10),
            Some((0, 10))
        );
    }

    #[test]
    fn the_main_file_of_a_torrent() {
        let file = |index, path: &str, size, first| TorrentFile {
            index,
            path: path.into(),
            size,
            selected: true,
            first,
        };
        let mut files = vec![
            file(0, "s1/e10.mkv", 1000, false),
            file(1, "s1/e2.mkv", 900, false),
            file(2, "sample.mkv", 10, false),
        ];
        let main = |f: &[TorrentFile]| main_file(f.iter().collect()).map(|f| f.index);
        assert_eq!(main(&files), Some(1));
        files[0].first = true;
        assert_eq!(main(&files), Some(0));
        assert_eq!(main(&[]), None);
    }

    #[test]
    fn names_are_one_segment() {
        assert_eq!(encode("a b/ç?.mkv"), "a%20b%2F%C3%A7%3F.mkv");
    }
}
