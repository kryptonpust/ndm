//! Videos sent in pieces (HLS and DASH), as a child module of `engine`.
//!
//! Such a job runs like this:
//!
//! 1. *resolving*: read the manifest, which by its content is an HLS playlist or a DASH
//!    manifest, choose the quality and find the pieces of the picture and (if apart)
//!    the sound. Encrypted and live videos end here;
//! 2. *transferring*: fetch pieces several at a time and write them in order into one
//!    part file, which is therefore playable from the start (see [`GrowingFile`]).
//!    After each piece the job notes how many pieces are written and where the file
//!    ends;
//! 3. *verifying* and *materialising* as for any file.
//!
//! A later run reads the manifest again, since the addresses of pieces expire. If it
//! is the same video (same pieces, lengths and paths), the part file is cut to the
//! noted end and the download goes on; otherwise it starts anew.
//!
//! Every address comes from the network: see [`HttpDriver::for_playlist`].

use std::io::Read as _;
use std::sync::atomic::AtomicBool;

use futures::StreamExt as _;
use ndm_hls::dash::{self, SingleFile, Track};
use ndm_hls::{ByteRange, HlsError, Init, Joiner, Master, Media, Piece, Playlist, Rewrite, Side};
use ndm_store::SegmentRecord;
use ndm_types::{Cookies, HlsInfo, HlsProblem, HlsQuality};
use reqwest::StatusCode;
use reqwest::header::CONTENT_RANGE;

use super::*;
use crate::fileio::write_all_at;
use crate::hasher::DualHasher;
use crate::http::{from_reqwest, parse_content_range};
use crate::limits::LiveLimit;
use crate::transfer::PartProgress;

/// Largest piece (and initialisation section) taken.
const MAX_PIECE: u64 = 64 << 20;
/// Read from the start of a file of which the manifest names no index.
const FILE_HEAD: u64 = 4 << 20;

/// What a piece is taken to hold before any has arrived.
const PIECE_GUESS: u64 = 8 << 20;

/// The room for the pieces of one job that are fetched but not yet written.
struct Budget {
    limit: u64,
    room: watch::Sender<Room>,
}

#[derive(Default)]
struct Room {
    /// The piece to be written next.
    next: usize,
    held: u64,
    /// The largest piece seen.
    largest: u64,
}

impl Budget {
    fn new(limit: u64) -> Arc<Self> {
        Arc::new(Self {
            limit,
            room: watch::Sender::default(),
        })
    }

    /// Everything before piece `next` has been taken out to be written.
    fn advance(&self, next: usize) {
        self.room.send_modify(|r| r.next = next);
    }
}

/// One piece's part of the [`Budget`], given back when dropped.
struct Share {
    budget: Arc<Budget>,
    index: usize,
    bytes: AtomicU64,
}

impl Share {
    fn new(budget: &Arc<Budget>, index: usize) -> Self {
        Self {
            budget: Arc::clone(budget),
            index,
            bytes: AtomicU64::new(0),
        }
    }

    /// Hold `bytes`, if there is room. The piece to be written next always may: the
    /// others wait for it, so it must never wait for them.
    fn take(&self, bytes: u64) -> bool {
        let more = bytes.saturating_sub(self.bytes.load(Ordering::Relaxed));
        let limit = self.budget.limit;
        let taken = more == 0
            || self.budget.room.send_if_modified(|r| {
                let fits = r.next == self.index || r.held.saturating_add(more) <= limit;
                if fits {
                    r.held = r.held.saturating_add(more);
                }
                fits
            });
        if taken {
            self.bytes.fetch_add(more, Ordering::Relaxed);
        }
        taken
    }

    /// Wait for room for a piece of `len` bytes (not known: of the largest so far).
    async fn reserve(&self, len: Option<u64>) {
        let mut changed = self.budget.room.subscribe();
        loop {
            let largest = changed.borrow_and_update().largest;
            let guess = if largest == 0 { PIECE_GUESS } else { largest };
            if self.take(len.unwrap_or(guess)) || changed.changed().await.is_err() {
                return;
            }
        }
    }

    /// Give everything back and wait until this is the piece to be written next.
    async fn wait_turn(&self) {
        self.release();
        let mut changed = self.budget.room.subscribe();
        let _ = changed.wait_for(|r| r.next == self.index).await;
    }

    fn release(&self) {
        let bytes = self.bytes.swap(0, Ordering::Relaxed);
        if bytes > 0 {
            self.budget
                .room
                .send_modify(|r| r.held = r.held.saturating_sub(bytes));
        }
    }

    fn arrived(&self, len: u64) {
        self.budget.room.send_if_modified(|r| {
            let larger = len > r.largest;
            r.largest = r.largest.max(len);
            larger
        });
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.release();
    }
}

/// The file of a video in pieces that is arriving, to read while it grows. It is
/// written from the front only, so everything before [`end`](Self::end) stays as it
/// is, unless the file is [`stopped`](Self::stopped).
#[derive(Clone)]
pub struct GrowingFile(Arc<Growth>);

struct Growth {
    path: PathBuf,
    end: AtomicU64,
    finished: AtomicBool,
    stopped: AtomicBool,
}

impl GrowingFile {
    /// Where the bytes are until the download finishes. Open it right away: an open
    /// file stays readable when it moves to its final name.
    pub fn path(&self) -> &Path {
        &self.0.path
    }

    /// One past the last byte of the last whole piece.
    pub fn end(&self) -> u64 {
        self.0.end.load(Ordering::Acquire)
    }

    /// Every piece is there: [`end`](Self::end) is the size of the file.
    pub fn finished(&self) -> bool {
        self.0.finished.load(Ordering::Acquire)
    }

    /// The download was paused, failed or began anew: nothing more comes, and what
    /// the path holds now may be something else.
    pub fn stopped(&self) -> bool {
        self.0.stopped.load(Ordering::Acquire)
    }
}

/// A run's hold on its [`GrowingFile`]: dropped, the file counts as stopped.
struct Publisher {
    inner: Arc<Inner>,
    id: JobId,
    file: Option<GrowingFile>,
}

impl Publisher {
    fn files(&self) -> std::sync::MutexGuard<'_, HashMap<JobId, GrowingFile>> {
        self.inner
            .growing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `path` holds whole pieces up to `end`.
    fn reached(&mut self, path: &Path, end: u64) {
        if let Some(f) = &self.file {
            f.0.end.store(end, Ordering::Release);
            return;
        }
        let file = GrowingFile(Arc::new(Growth {
            path: path.to_owned(),
            end: AtomicU64::new(end),
            finished: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        }));
        self.files().insert(self.id, file.clone());
        self.file = Some(file);
    }

    /// No more pieces will come: readers need not wait for the checks that follow.
    fn complete(&self) {
        if let Some(f) = &self.file {
            f.0.finished.store(true, Ordering::Release);
        }
    }

    /// Let go of the file; unless it is complete, its readers must stop.
    fn stop(&mut self) {
        if let Some(f) = self.file.take() {
            if !f.finished() {
                f.0.stopped.store(true, Ordering::Release);
            }
            self.files().remove(&self.id);
        }
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        self.stop();
    }
}

/// What a request for one resource ended with: its bytes, or that it is not there
/// (any more) at this address.
type Got = Result<Vec<u8>, JobError>;

/// The bytes (or that they are gone), where they were found, and the size of the file.
type Answered = (Got, Url, Option<u64>);

/// An answer to a request that had no share to fit in.
fn whole(answer: Option<Answered>) -> Result<Answered, FetchError> {
    answer.ok_or_else(|| FetchError::fatal(ErrorClass::Local, "a piece did not fit in memory"))
}

/// What the manifest of one video says.
struct Loaded {
    master: Option<Master>,
    video: Media,
    audio: Option<Media>,
    /// Declared bits per second of the chosen quality.
    bandwidth: u64,
    /// Where the video's media playlist (or the manifest) was found.
    media_url: Url,
}

impl Loaded {
    /// Why this video cannot be taken.
    fn check(&self) -> Result<(), HlsError> {
        self.video.check()?;
        if let Some(a) = &self.audio {
            a.check()?;
            if a.init.is_none() || self.video.init.is_none() {
                return Err(HlsError::SeparateSoundInTs);
            }
        }
        Ok(())
    }
}

enum LoadError {
    Fetch(FetchError),
    Video(HlsError),
}

impl From<FetchError> for LoadError {
    fn from(e: FetchError) -> Self {
        LoadError::Fetch(e)
    }
}

impl From<HlsError> for LoadError {
    fn from(e: HlsError) -> Self {
        LoadError::Video(e)
    }
}

/// What all requests of one job share.
struct Fetcher {
    engine: Engine,
    http: HttpDriver,
    retry: RetryPolicy,
    job_bw: Arc<LiveLimit>,
    net_bytes: AtomicU64,
}

impl Fetcher {
    /// The bytes of `url` (or of `range` of it), at most `limit`, and where they were
    /// found. Transient failures are retried.
    async fn fetch(
        &self,
        url: &Url,
        range: Option<ByteRange>,
        limit: u64,
    ) -> Result<(Got, Url), FetchError> {
        if range.is_some_and(|r| r.len > limit) {
            return Err(video_failed(&HlsError::TooLarge));
        }
        let (got, found, _) = whole(self.ask(url, range, limit, false, None).await?)?;
        Ok((got, found))
    }

    /// [`Self::fetch`] of one piece, within its share of the job's memory: one for which
    /// there is no room is dropped and asked for again when its turn has come.
    async fn piece(
        &self,
        url: &Url,
        range: Option<ByteRange>,
        share: &Share,
    ) -> Result<(Got, Url), FetchError> {
        if range.is_some_and(|r| r.len > MAX_PIECE) {
            return Err(video_failed(&HlsError::TooLarge));
        }
        share.reserve(range.map(|r| r.len)).await;
        let mut answer = self.ask(url, range, MAX_PIECE, false, Some(share)).await?;
        if answer.is_none() {
            share.wait_turn().await;
            answer = self.ask(url, range, MAX_PIECE, false, Some(share)).await?;
        }
        let (got, found, _) = whole(answer)?;
        if let Ok(body) = &got {
            share.arrived(body.len() as u64);
        }
        Ok((got, found))
    }

    /// The first `len` bytes of `url` (all of a shorter file), and the file's size.
    async fn start_of(&self, url: &Url, len: u64) -> Result<(Vec<u8>, u64), FetchError> {
        let range = Some(ByteRange { offset: 0, len });
        let (got, _, total) = whole(self.ask(url, range, len, true, None).await?)?;
        let body = got.map_err(FetchError::Fatal)?;
        let total =
            total.ok_or_else(|| FetchError::fatal(ErrorClass::Protocol, "the file has no size"))?;
        Ok((body, total))
    }

    async fn ask(
        &self,
        url: &Url,
        range: Option<ByteRange>,
        limit: u64,
        may_be_short: bool,
        share: Option<&Share>,
    ) -> Result<Option<Answered>, FetchError> {
        let host = self.engine.host(url);
        let retry = RetryPolicy {
            host: Some(Arc::clone(&host)),
            ..self.retry.with_own_budget()
        };
        retry
            .run(|| async {
                let _slot = host
                    .slots
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|_| FetchError::Cancelled)?;
                // Waiting out the host's pace (or its `Retry-After`) takes none of
                // the connections that other downloads share.
                host.before_request().await;
                let _conn = self
                    .engine
                    .inner
                    .gate
                    .acquire()
                    .await
                    .ok_or(FetchError::Cancelled)?;
                self.once(url, range, limit, may_be_short, share).await
            })
            .await
    }

    async fn once(
        &self,
        url: &Url,
        range: Option<ByteRange>,
        limit: u64,
        may_be_short: bool,
        share: Option<&Share>,
    ) -> Result<Option<Answered>, FetchError> {
        let resp = self.http.get(url, range.map(|r| (r.offset, r.len))).await?;
        let status = resp.status();
        let found = resp.url().clone();
        let expected = if range.is_some() {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        };
        if status != expected {
            if matches!(
                status,
                StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::GONE
            ) {
                return match self.http.classify_status(status, resp.headers()) {
                    FetchError::Fatal(e) => Ok(Some((Err(e), found, None))),
                    other => Err(other),
                };
            }
            if range.is_some() && status == StatusCode::OK {
                return Err(FetchError::fatal(
                    ErrorClass::Protocol,
                    "the server cannot send parts of its files",
                ));
            }
            return Err(self.http.classify_status(status, resp.headers()));
        }
        let mut total = None;
        if let Some(r) = range {
            let sent = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range);
            total = sent.as_ref().and_then(|c| c.total);
            if sent.is_none_or(|c| c.first != r.offset) {
                return Err(FetchError::fatal(
                    ErrorClass::Protocol,
                    "the server sent another part than the one asked for",
                ));
            }
        }
        if resp.content_length().is_some_and(|l| l > limit) {
            return Err(video_failed(&HlsError::TooLarge));
        }
        let mut body = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(from_reqwest)?;
            if body.len() as u64 + chunk.len() as u64 > limit {
                return Err(video_failed(&HlsError::TooLarge));
            }
            if share.is_some_and(|s| !s.take(body.len() as u64 + chunk.len() as u64)) {
                return Ok(None);
            }
            self.job_bw.take(chunk.len()).await;
            self.engine.inner.global_bw.take(chunk.len()).await;
            self.net_bytes
                .fetch_add(chunk.len() as u64, Ordering::Relaxed);
            body.extend_from_slice(&chunk);
        }
        let wanted = range.map(|r| match total {
            Some(total) if may_be_short => r.len.min(total),
            _ => r.len,
        });
        if wanted.is_some_and(|len| body.len() as u64 != len) {
            return Err(FetchError::transient("a part of a file came cut short"));
        }
        Ok(Some((Ok(body), found, total)))
    }

    /// A playlist or manifest, and where it was found.
    async fn text(&self, url: &Url) -> Result<(String, Url), LoadError> {
        let (got, found) = self.fetch(url, None, ndm_hls::MAX_TEXT as u64).await?;
        let body = got.map_err(FetchError::Fatal)?;
        Ok((String::from_utf8_lossy(&body).into_owned(), found))
    }

    async fn media(&self, url: &Url) -> Result<(Media, Url), LoadError> {
        let (text, found) = self.text(url).await?;
        match ndm_hls::parse(&found, &text)? {
            Playlist::Media(m) => Ok((m, found)),
            Playlist::Master(_) => {
                Err(HlsError::Malformed("a playlist of playlists of playlists".into()).into())
            }
        }
    }

    /// The pieces of a DASH track that is one whole file, from its index.
    async fn file_track(&self, file: SingleFile) -> Result<Media, LoadError> {
        let url = &file.url;
        let part = async |range: ByteRange| -> Result<Vec<u8>, LoadError> {
            let (got, _) = self.fetch(url, Some(range), MAX_PIECE).await?;
            Ok(got.map_err(FetchError::Fatal)?)
        };
        let (init, pieces) = if let Some(index) = file.index {
            let init = file.init.unwrap_or(ByteRange {
                offset: 0,
                len: index.offset,
            });
            let pieces = ndm_hls::sidx_pieces(&part(index).await?, index.offset)?;
            (init, pieces)
        } else {
            let (head, total) = self.start_of(url, FILE_HEAD).await?;
            let layout = ndm_hls::file_layout(&head)?;
            let init = ByteRange {
                offset: 0,
                len: layout.init_end,
            };
            let mut pieces = Vec::new();
            if let Some(at) = layout.sidx {
                pieces = ndm_hls::sidx_pieces(&head[at.clone()], at.start as u64)?;
                let end = pieces.last().map_or(0, |(r, _)| r.offset + r.len);
                // An index of the first part only would cut the video short: all
                // that may follow is the list of places at the end.
                if end < total {
                    let rest = ByteRange {
                        offset: end,
                        len: 8.min(total - end),
                    };
                    if !matches!(part(rest).await?.get(4..8), Some(b"mfra" | b"free")) {
                        pieces.clear();
                    }
                }
            }
            if pieces.is_empty() {
                // Small enough to take in one go.
                let len = total.saturating_sub(init.len);
                if len == 0 || len > MAX_PIECE {
                    return Err(HlsError::Unsupported("its large file has no index").into());
                }
                let rest = ByteRange {
                    offset: init.len,
                    len,
                };
                pieces.push((rest, 0.0));
            }
            (init, pieces)
        };
        Ok(Media {
            pieces: pieces
                .into_iter()
                .map(|(range, seconds)| Piece {
                    url: url.clone(),
                    seconds,
                    byte_range: Some(range),
                })
                .collect(),
            init: Some(Init {
                url: url.clone(),
                byte_range: Some(init),
            }),
            ended: true,
            ..Media::default()
        })
    }

    async fn track(&self, track: Track) -> Result<Media, LoadError> {
        match track {
            Track::Pieces(media) => Ok(media),
            Track::File(file) => self.file_track(file).await,
        }
    }

    /// Read everything that says what is to be fetched.
    async fn load(&self, url: &Url, height: Option<u32>) -> Result<Loaded, LoadError> {
        let (text, found) = self.text(url).await?;
        // A DASH manifest is XML; everything else is read as a playlist.
        if text
            .trim_start_matches('\u{feff}')
            .trim_start()
            .starts_with('<')
        {
            let dash = dash::parse(&found, &text, height)?;
            let video = self.track(dash.video).await?;
            let audio = match dash.audio {
                Some(a) => Some(self.track(a).await?),
                None => None,
            };
            return Ok(Loaded {
                master: Some(dash.master),
                video,
                audio,
                bandwidth: dash.bandwidth,
                media_url: found,
            });
        }
        let master = match ndm_hls::parse(&found, &text)? {
            Playlist::Media(video) => {
                return Ok(Loaded {
                    master: None,
                    video,
                    audio: None,
                    bandwidth: 0,
                    media_url: found,
                });
            }
            Playlist::Master(m) => m,
        };
        let choice = ndm_hls::choose(&master, height)
            .ok_or_else(|| HlsError::Malformed("no quality on offer".into()))?;
        let bandwidth = choice.variant.bandwidth;
        let (video, media_url) = self.media(&choice.variant.url).await?;
        let audio = match choice.audio.and_then(|a| a.url.as_ref()) {
            Some(u) => Some(self.media(u).await?.0),
            None => None,
        };
        Ok(Loaded {
            master: Some(master),
            video,
            audio,
            bandwidth,
            media_url,
        })
    }
}

/// A piece to fetch, in the order it is written.
struct Item {
    side: Side,
    url: Url,
    range: Option<ByteRange>,
    /// When it starts to play.
    start: f64,
    seconds: f64,
}

/// The pieces of picture and sound, alternating by time.
fn items(loaded: &Loaded) -> Vec<Item> {
    let list = |side, media: &Media| {
        let mut start = 0.0;
        media
            .pieces
            .iter()
            .map(|p| {
                let item = Item {
                    side,
                    url: p.url.clone(),
                    range: p.byte_range,
                    start,
                    seconds: p.seconds,
                };
                start += p.seconds;
                item
            })
            .collect::<Vec<_>>()
    };
    let mut video = list(Side::Video, &loaded.video).into_iter().peekable();
    let mut audio = loaded
        .audio
        .as_ref()
        .map(|a| list(Side::Audio, a))
        .unwrap_or_default()
        .into_iter()
        .peekable();
    let mut out = Vec::new();
    loop {
        let sound_first = match (video.peek(), audio.peek()) {
            (Some(v), Some(a)) => a.start < v.start,
            (Some(_), None) => false,
            (None, Some(_)) => true,
            (None, None) => return out,
        };
        out.extend(if sound_first {
            audio.next()
        } else {
            video.next()
        });
    }
}

/// What makes it the same video again: how many pieces, how long, and where on their
/// servers. Not the queries, which carry the changing signatures.
fn fingerprint(loaded: &Loaded, items: &[Item]) -> String {
    let mut h = blake3::Hasher::new();
    for init in [Some(&loaded.video), loaded.audio.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|m| m.init.as_ref())
    {
        h.update(format!("init {} {:?}\n", init.url.path(), init.byte_range).as_bytes());
    }
    for i in items {
        let line = format!(
            "{:?} {} {} {:?}\n",
            i.side,
            i.seconds,
            i.url.path(),
            i.range
        );
        h.update(line.as_bytes());
    }
    h.finalize().to_hex().to_string()
}

/// How far a job got: stored (with the end of the file) after each piece.
struct Journal {
    /// Pieces written.
    pieces: usize,
    /// Number of the next MP4 fragment.
    sequence: u32,
    /// [`fingerprint`] and the hash of the file's head.
    video: String,
}

impl Journal {
    fn encode(&self) -> Vec<u8> {
        format!("hls1 {} {} {}", self.pieces, self.sequence, self.video).into_bytes()
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut words = std::str::from_utf8(bytes)
            .ok()?
            .strip_prefix("hls1 ")?
            .split(' ');
        Some(Self {
            pieces: words.next()?.parse().ok()?,
            sequence: words.next()?.parse().ok()?,
            video: words.next()?.to_owned(),
        })
    }
}

/// Names that say nothing about the video.
const PLAIN_NAMES: [&str; 6] = [
    "index",
    "master",
    "playlist",
    "chunklist",
    "manifest",
    "video",
];

/// The video's name from the address of its manifest: the file name, or if that says
/// nothing, the folder above it.
fn title_of(url: &Url) -> Option<String> {
    url.path_segments()?.rev().find_map(|segment| {
        let name = percent_encoding::percent_decode_str(segment).decode_utf8_lossy();
        let stem = match name.rsplit_once('.') {
            Some((stem, ext))
                if ["m3u8", "m3u", "mpd"]
                    .iter()
                    .any(|e| ext.eq_ignore_ascii_case(e)) =>
            {
                stem
            }
            _ => &name,
        };
        if PLAIN_NAMES.iter().any(|p| p.eq_ignore_ascii_case(stem)) {
            return None;
        }
        crate::filename::sanitise(stem)
    })
}

/// `name`: what the caller wants it to be called.
pub(super) fn file_name(name: Option<&str>, url: &Url, extension: &str) -> String {
    // A name may hold what separates folders.
    let given = name.map(|n| n.replace(['/', '\\'], "-"));
    let stem = given
        .filter(|n| !n.trim().is_empty())
        .or_else(|| title_of(url))
        .unwrap_or_else(|| "video".to_string());
    crate::filename::sanitise(&format!("{stem}.{extension}"))
        .unwrap_or_else(|| format!("video.{extension}"))
}

fn video_failed(e: &HlsError) -> FetchError {
    FetchError::fatal(ErrorClass::Permanent, e.to_string())
}

/// The size the whole video is likely to have.
fn estimate(written: u64, done: f64, total: f64, bandwidth: u64) -> u64 {
    // Lengths and sizes are far inside what `f64` holds exactly enough.
    let guess = if done > 0.0 {
        written as f64 * (total / done)
    } else {
        bandwidth as f64 * total / 8.0
    };
    (guess as u64).max(written.saturating_add(u64::from(done < total)))
}

/// The head of the file and how its fragments are renumbered.
struct Head {
    bytes: Vec<u8>,
    joiner: Option<Joiner>,
    /// MP4 pieces; otherwise transport stream.
    mp4: bool,
}

impl Engine {
    /// The arriving file of a video in pieces. `None` before its first piece is
    /// written, and while the job is not running.
    pub fn growing_file(&self, id: JobId) -> Option<GrowingFile> {
        self.inner
            .growing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
            .cloned()
    }

    fn fetcher(
        &self,
        req: &JobRequest,
        url: &Url,
        job_bw: Arc<LiveLimit>,
        stop: CancellationToken,
    ) -> Result<Fetcher, JobError> {
        let cfg = &self.inner.cfg;
        let client = self
            .inner
            .client_for(req)
            .map_err(|e| JobError::new(ErrorClass::Local, e.to_string()))?;
        let http = HttpDriver::new(client, &req.headers, cfg.max_retry_after)
            .map_err(fetch_to_job_error)?
            .with_origin(url)
            .for_playlist(url);
        Ok(Fetcher {
            engine: self.clone(),
            http,
            retry: RetryPolicy {
                cfg: Arc::clone(cfg),
                host: None,
                failures_without_progress: Arc::new(AtomicU32::new(0)),
                max_failures: req.policy.max_retries,
                stop,
            },
            job_bw,
            net_bytes: AtomicU64::new(0),
        })
    }

    /// What the video behind a playlist or manifest offers, without downloading it. A video that
    /// cannot be taken is not an error: [`HlsInfo::problem`] says why.
    pub async fn inspect_hls(
        &self,
        url: &Url,
        headers: Vec<(String, String)>,
        cookies: Cookies,
    ) -> Result<HlsInfo, EngineError> {
        #[cfg(not(target_os = "android"))]
        if let Some(page) = ndm_types::youtube_page(url.as_str()) {
            return self.inspect_youtube(&page).await;
        }
        let mut req = JobRequest::to_dir(
            Source::Hls {
                url: url.clone(),
                height: None,
                name: None,
            },
            PathBuf::new(),
        );
        req.headers = headers;
        req.cookies = cookies;
        req.policy.max_retries = 2;
        let fetcher = self
            .fetcher(&req, url, Arc::default(), CancellationToken::new())
            .map_err(|e| EngineError::Video(e.message))?;
        let title = title_of(url);
        let problem_of = |e: &HlsError| match e {
            HlsError::Encrypted => Some(HlsProblem::Encrypted),
            HlsError::Live => Some(HlsProblem::Live),
            HlsError::SeparateSoundInTs => Some(HlsProblem::SeparateSoundInTs),
            _ => None,
        };
        let loaded = match fetcher.load(url, None).await {
            Ok(l) => l,
            Err(LoadError::Video(e)) => match problem_of(&e) {
                Some(problem) => {
                    return Ok(HlsInfo {
                        title,
                        qualities: Vec::new(),
                        seconds: 0,
                        problem: Some(problem),
                    });
                }
                None => return Err(EngineError::Video(e.to_string())),
            },
            Err(LoadError::Fetch(e)) => {
                return Err(EngineError::Video(fetch_to_job_error(e).message));
            }
        };
        let problem = match loaded.check() {
            Ok(()) => None,
            Err(e) => Some(problem_of(&e).ok_or_else(|| EngineError::Video(e.to_string()))?),
        };
        // A live playlist lists only the last moments.
        let seconds = if problem == Some(HlsProblem::Live) {
            0.0
        } else {
            loaded.video.seconds()
        };
        let size = |bandwidth: u64| {
            (bandwidth > 0 && seconds > 0.0).then_some((bandwidth as f64 * seconds / 8.0) as u64)
        };
        let mut qualities: Vec<HlsQuality> = Vec::new();
        for v in loaded.master.iter().flat_map(|m| &m.variants) {
            // One entry per height, the one a download of that height would take.
            let Some(taken) = loaded
                .master
                .as_ref()
                .and_then(|m| ndm_hls::choose(m, v.height))
                .map(|c| c.variant)
            else {
                continue;
            };
            if qualities.iter().all(|q| q.height != taken.height) {
                qualities.push(HlsQuality {
                    height: taken.height,
                    width: taken.width,
                    bandwidth: (taken.bandwidth > 0).then_some(taken.bandwidth),
                    estimated_bytes: size(taken.bandwidth),
                });
            }
        }
        qualities.sort_by_key(|q| std::cmp::Reverse((q.height, q.bandwidth)));
        if qualities.is_empty() {
            qualities.push(HlsQuality {
                height: None,
                width: None,
                bandwidth: None,
                estimated_bytes: None,
            });
        }
        Ok(HlsInfo {
            title,
            qualities,
            seconds: seconds.round() as u64,
            problem,
        })
    }

    /// The head of the file: the initialisation section, joined when the sound is apart.
    async fn head_of(&self, fetcher: &Fetcher, loaded: &Loaded) -> Result<Head, LoadError> {
        let init = async |media: &Media| -> Result<Option<Vec<u8>>, LoadError> {
            let Some(init) = &media.init else {
                return Ok(None);
            };
            let (got, _) = fetcher.fetch(&init.url, init.byte_range, MAX_PIECE).await?;
            Ok(Some(got.map_err(FetchError::Fatal)?))
        };
        let video = init(&loaded.video).await?;
        let audio = match &loaded.audio {
            Some(a) => init(a).await?,
            None => None,
        };
        Ok(match (video, audio) {
            (Some(v), Some(a)) => {
                let (bytes, joiner) = ndm_hls::join_init(&v, &a)?;
                Head {
                    bytes,
                    joiner: Some(joiner),
                    mp4: true,
                }
            }
            (Some(bytes), None) => {
                ndm_hls::check_init(&bytes)?;
                Head {
                    bytes,
                    joiner: None,
                    mp4: true,
                }
            }
            (None, _) => Head {
                bytes: Vec::new(),
                joiner: None,
                mp4: false,
            },
        })
    }

    pub(super) async fn run_hls_job(
        &self,
        record: JobRecord,
        url: Url,
        height: Option<u32>,
        cancel: CancellationToken,
        progress: watch::Sender<Progress>,
    ) -> Result<JobOutcome, EngineError> {
        let (id, store, cfg) = (record.id, &self.inner.store, &self.inner.cfg);
        let request = &record.request;
        let name = match &request.source {
            Source::Hls { name, .. } => name.clone(),
            _ => None,
        };
        let mut resolved = record.resolved.clone();
        let fail = |resolved: Option<&Resolved>, class, message: String| {
            self.fail(id, &record, resolved, JobError::new(class, message))
        };
        if matches!(request.dest, Destination::CacheOnly) && self.inner.cas.is_none() {
            return fail(
                None,
                ErrorClass::Permanent,
                "a cache-only job needs a configured cache".into(),
            );
        }
        store.set_state(id, &JobState::Resolving)?;
        progress.send_modify(|p| p.phase = "resolving");

        let job_bw = Arc::new(LiveLimit::new(
            store.get_job(id)?.request.policy.max_bytes_per_sec,
        ));
        self.inner
            .job_limits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, Arc::clone(&job_bw));
        let _limit_guard = JobLimitGuard {
            inner: Arc::clone(&self.inner),
            id,
        };
        let fetcher = match self.fetcher(request, &url, job_bw, cancel.clone()) {
            Ok(f) => f,
            Err(e) => return self.fail(id, &record, resolved.as_ref(), e),
        };
        let at_once = connections(&request.policy, cfg);
        // Pieces written when the playlist was last read anew: it must pay off.
        let mut renewed_at: Option<usize> = None;
        // The video turned out another one during this run.
        let mut changed = false;
        let mut growing = Publisher {
            inner: Arc::clone(&self.inner),
            id,
            file: None,
        };

        macro_rules! stop_on {
            ($error:expr) => {
                match $error {
                    LoadError::Video(e) => {
                        return fail(resolved.as_ref(), ErrorClass::Permanent, e.to_string());
                    }
                    LoadError::Fetch(FetchError::Cancelled) => return self.pause(id),
                    LoadError::Fetch(FetchError::DiskFull(m)) => return self.wait_for_space(id, &m),
                    LoadError::Fetch(e) => {
                        return self.fail(id, &record, resolved.as_ref(), fetch_to_job_error(e));
                    }
                }
            };
        }

        'attempt: loop {
            if cancel.is_cancelled() {
                return self.pause(id);
            }
            // ---- resolve: the playlists and the head of the file ----
            let loaded = match fetcher.load(&url, height).await {
                Ok(l) => l,
                Err(e) => stop_on!(e),
            };
            if let Err(e) = loaded.check() {
                stop_on!(LoadError::Video(e));
            }
            let head = match self.head_of(&fetcher, &loaded).await {
                Ok(h) => h,
                Err(e) => stop_on!(e),
            };
            let items = items(&loaded);
            let video = format!(
                "{}:{}",
                fingerprint(&loaded, &items),
                blake3::hash(&head.bytes).to_hex()
            );
            let total_seconds: f64 = items.iter().map(|i| i.seconds).sum();

            // ---- go on where the last run stopped, or start the file ----
            let noted = store
                .load_hash_checkpoint(id)?
                .and_then(|(end, bytes)| Some((end, Journal::decode(&bytes)?)));
            let same = noted.as_ref().filter(|(end, j)| {
                j.video == video
                    && j.pieces <= items.len()
                    && resolved.as_ref().is_some_and(|r| {
                        std::fs::metadata(&r.part_path).is_ok_and(|m| m.len() >= *end)
                    })
            });
            let (file, mut end, mut written, mut sequence) = match same {
                Some((end, journal)) => {
                    let Some(r) = resolved.as_mut() else {
                        return Err(EngineError::NotRunnable(id, "no part file"));
                    };
                    r.final_url = loaded.media_url.to_string();
                    store.set_resolved(id, r)?;
                    let file = OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(&r.part_path)
                        .and_then(|f| f.set_len(*end).map(|()| f));
                    match file {
                        Ok(f) => (f, *end, journal.pieces, journal.sequence),
                        Err(e) => return fail(Some(r), ErrorClass::Local, e.to_string()),
                    }
                }
                None => {
                    // Before the file is written anew: its readers must let go.
                    growing.stop();
                    let mut restarts = resolved.as_ref().map_or(0, |r| r.restarts);
                    if noted.as_ref().is_some_and(|(_, j)| j.video != video) {
                        restarts += 1;
                        store.log(
                            Some(id),
                            "restart",
                            &format!("the video changed (#{restarts})"),
                        )?;
                        if std::mem::replace(&mut changed, true) || restarts > cfg.max_restarts {
                            return fail(
                                resolved.as_ref(),
                                ErrorClass::Protocol,
                                "the video kept changing while it was downloaded".into(),
                            );
                        }
                    }
                    let extension = if head.mp4 { "mp4" } else { "ts" };
                    let probe = Probe {
                        final_url: loaded.media_url.clone(),
                        size: None,
                        // Pausing keeps what is there.
                        accepts_ranges: true,
                        validators: Validators::default(),
                        filename: file_name(name.as_deref(), &url, extension),
                        content_type: Some(
                            if head.mp4 { "video/mp4" } else { "video/mp2t" }.into(),
                        ),
                    };
                    let mut r = self.build_resolved(&record, &probe, restarts, false, id);
                    r.together =
                        request
                            .policy
                            .together
                            .as_ref()
                            .map(|_| ndm_types::TogetherInfo {
                                note: Some(
                                    "Only this device: a video in pieces is not shared out".into(),
                                ),
                                ..Default::default()
                            });
                    if let Some(old) = resolved.take()
                        && old.part_path != r.part_path
                    {
                        let _ = std::fs::remove_file(&old.part_path);
                    }
                    store.save_fresh_resolution(id, &r)?;
                    let file = prepare_part(&r, true)
                        .and_then(|f| write_all_at(&f, &head.bytes, 0).map(|()| f));
                    let r = resolved.insert(r);
                    match file {
                        Ok(f) => (f, head.bytes.len() as u64, 0, 1),
                        Err(e) if is_disk_full(&e) => {
                            return self.wait_for_space(id, &e.to_string());
                        }
                        Err(e) => {
                            let message = format!("cannot prepare {}: {e}", r.part_path.display());
                            return fail(Some(r), ErrorClass::Local, message);
                        }
                    }
                }
            };
            let Some(current) = resolved.clone() else {
                return Err(EngineError::NotRunnable(id, "no part file"));
            };
            let file = Arc::new(file);

            // ---- transfer ----
            store.set_state(id, &JobState::Transferring)?;
            let mut done_seconds: f64 = items.iter().take(written).map(|i| i.seconds).sum();
            let head_len = head.bytes.len() as u64;
            let report = |end: u64, done: f64| {
                let size = estimate(end, done, total_seconds, loaded.bandwidth);
                progress.send_modify(|p| {
                    p.filename.clone_from(&current.filename);
                    p.total = None;
                    // The head of the file alone is nothing to show or to play.
                    p.bytes_done = if end > head_len { end } else { 0 };
                    p.phase = "transferring";
                    // The size is not known: one part measured against the likely
                    // size shows how much of the playing time is there.
                    // Before the first piece there may be nothing to measure against.
                    p.parts = if done > 0.0 || loaded.bandwidth > 0 {
                        vec![PartProgress {
                            start: 0,
                            end: size.max(1),
                            done: end.min(size),
                            active: done < total_seconds,
                        }]
                    } else {
                        Vec::new()
                    };
                });
                size
            };
            report(end, done_seconds);
            if written > 0 {
                growing.reached(&current.part_path, end);
            }

            // `buffered` yields in order and never holds more than `at_once` pieces, nor
            // much more of them than the budget.
            let budget = Budget::new(cfg.hls_buffer_bytes);
            let wanted: Vec<_> = items
                .iter()
                .skip(written)
                .map(|item| (item.url.clone(), item.range))
                .collect();
            let fetcher_ref = &fetcher;
            let mut pieces = futures::stream::iter(wanted.into_iter().enumerate())
                .map(|(index, (url, range))| {
                    let share = Share::new(&budget, index);
                    async move {
                        let got = fetcher_ref.piece(&url, range, &share).await;
                        (got, share)
                    }
                })
                .buffered(at_once);
            let mut taken = 0;
            loop {
                let next = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return self.pause(id),
                    n = pieces.next() => n,
                };
                // The share is kept until the piece is on disk.
                let Some((next, _share)) = next else { break };
                taken += 1;
                budget.advance(taken);
                let bytes = match next {
                    Ok((Ok(bytes), _)) => bytes,
                    Ok((Err(gone), _)) => {
                        // Addresses of pieces expire: read the playlist again.
                        if renewed_at.is_none_or(|at| written > at) {
                            renewed_at = Some(written);
                            store.log(Some(id), "renewed", "the piece addresses had expired")?;
                            continue 'attempt;
                        }
                        return self.fail(id, &record, Some(&current), gone);
                    }
                    Err(e) => stop_on!(LoadError::Fetch(e)),
                };
                let Some(item) = items.get(written) else {
                    break;
                };
                let data = if head.mp4 {
                    let how = Rewrite {
                        source_offset: item.range.map_or(0, |r| r.offset),
                        track: head.joiner.map(|j| j.track(item.side)),
                    };
                    match ndm_hls::rewrite_fragment(&bytes, how, &mut sequence) {
                        Ok(d) => d,
                        Err(e) => stop_on!(LoadError::Video(e)),
                    }
                } else if bytes.first() == Some(&0x47) {
                    bytes
                } else {
                    return fail(
                        Some(&current),
                        ErrorClass::Protocol,
                        "a piece of this video is not in a format NDM knows".into(),
                    );
                };
                let new_end = end + data.len() as u64;
                if let Some(e) = too_large(request, new_end) {
                    // Whatever the class says, this part is of no use.
                    return self.fail(id, &record, Some(&current), e);
                }
                written += 1;
                done_seconds += item.seconds;
                let size = estimate(new_end, done_seconds, total_seconds, loaded.bandwidth);
                let journal = Journal {
                    pieces: written,
                    sequence,
                    video: video.clone(),
                };
                let (file, store, at) = (Arc::clone(&file), store.clone(), end);
                // The data is on disk before the database says so.
                let saved = tokio::task::spawn_blocking(move || -> Result<(), FetchError> {
                    write_all_at(&file, &data, at)?;
                    file.sync_data()?;
                    let segment = SegmentRecord {
                        start: 0,
                        end: size.max(new_end),
                        done: new_end,
                    };
                    store
                        .checkpoint_with_hash(id, &[segment], Some((new_end, &journal.encode())))
                        .map_err(|e| {
                            FetchError::fatal(ErrorClass::Local, format!("checkpoint failed: {e}"))
                        })
                })
                .await
                .map_err(|e| EngineError::Video(format!("writer task failed: {e}")))?;
                if let Err(e) = saved {
                    stop_on!(LoadError::Fetch(e));
                }
                end = new_end;
                growing.reached(&current.part_path, end);
                report(end, done_seconds);
            }
            drop(pieces);

            let bytes = fetcher.net_bytes.load(Ordering::Relaxed);
            let restarts = current.restarts;
            growing.complete();
            return self
                .finish_hls(
                    record.clone(),
                    current,
                    end,
                    restarts,
                    bytes,
                    cancel,
                    progress,
                )
                .await;
        }
    }

    /// Verify and place the finished file.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn finish_hls(
        &self,
        record: JobRecord,
        resolved: Resolved,
        size: u64,
        restarts: u32,
        bytes_downloaded: u64,
        cancel: CancellationToken,
        progress: watch::Sender<Progress>,
    ) -> Result<JobOutcome, EngineError> {
        let (id, store) = (record.id, &self.inner.store);
        let fail = |class, message: String| {
            self.fail(id, &record, Some(&resolved), JobError::new(class, message))
        };
        store.set_state(id, &JobState::Verifying)?;
        progress.send_modify(|p| p.phase = "verifying");
        let (path, hash, expect, stop) = (
            resolved.part_path.clone(),
            self.wants_hash(&record.request),
            record.request.expect.clone(),
            cancel.clone(),
        );
        let checked = tokio::task::spawn_blocking(move || {
            let digests = if hash {
                match hash_file(&path, &stop)? {
                    Some(d) => Some(d),
                    None => return Ok(None),
                }
            } else {
                None
            };
            let git = match &expect {
                Some(want) => git_mismatch(want, &path, size)?,
                None => None,
            };
            Ok::<_, std::io::Error>(Some((digests, git)))
        })
        .await
        .map_err(std::io::Error::other)
        .and_then(|r| r);
        let (digests, git) = match checked {
            Ok(Some(c)) => c,
            Ok(None) => return self.pause(id),
            Err(e) => return fail(ErrorClass::Local, e.to_string()),
        };
        if let Some(message) = digests
            .as_ref()
            .and_then(|d| mismatch(&record.request, d))
            .or(git)
        {
            return fail(ErrorClass::Integrity, message);
        }
        store.set_state(id, &JobState::Materialising)?;
        progress.send_modify(|p| p.phase = "materialising");
        let job = MaterialiseJob {
            store: store.clone(),
            cas: self.inner.cas.clone(),
            record: record.clone(),
            resolved: resolved.clone(),
            digests,
            size,
            restarts,
            bytes_downloaded,
            pause: self.inner.cfg.debug_materialise_delay,
        };
        let receipt = match tokio::task::spawn_blocking(move || materialise(job))
            .await
            .map_err(std::io::Error::other)
            .and_then(|r| r)
        {
            Ok(r) => r,
            Err(e) if is_disk_full(&e) => {
                return self.wait_for_space(id, &format!("while materialising: {e}"));
            }
            Err(e) => return fail(ErrorClass::Local, e.to_string()),
        };
        store.finish_job(&receipt)?;
        progress.send_modify(|p| {
            p.bytes_done = size;
            p.total = Some(size);
            p.parts.clear();
            p.phase = "done";
        });
        Ok(JobOutcome::Done(receipt))
    }
}

/// The digests of the whole file; `None` when stopped.
fn hash_file(path: &Path, stop: &CancellationToken) -> std::io::Result<Option<Digests>> {
    let mut file = File::open(path)?;
    let mut hasher = DualHasher::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if stop.is_cancelled() {
            return Ok(None);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(Some(hasher.finish()));
        }
        hasher.update(&buf[..n]);
    }
}
