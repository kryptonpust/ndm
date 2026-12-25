//! What other devices may ask of this one. Every request passes, in this order: it belongs to
//! this connection and is new; its device is in the group *now*; the device is not asking too
//! often; its role allows it; and only then this device's own settings.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use futures::StreamExt as _;
use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use ndm_proto::{DeviceLogEntry, Role};
use ndm_types::JobId;
use serde::Serialize;
use serde_json::Value;
use tokio::io::AsyncReadExt as _;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::channel::Channel;
use crate::group::{Device, MAX_PER_MESSAGE, batch_len};
use crate::identity::DeviceId;
use crate::mesh::{Inner, LastTimes};
use crate::session::{PeerConn, close};
use crate::wire::{
    Answer, BlobInfo, Call, EventFrame, Refusal, RefusalCode, Request, SyncAnswer, recv, send,
};
use crate::{MeshError, lock, policy, wire};

/// Requests a device may make: this many a second, with bursts of [`BURST`].
const PER_SECOND: u32 = 20;
const BURST: u32 = 200;
/// File copies at the same time per device.
const FETCHES: usize = 4;
/// Event streams at the same time per device.
const FOLLOWERS: usize = 8;
/// How long the first frame of a stream may take.
const FIRST_FRAME: Duration = Duration::from_secs(20);
/// Repeated reading (lists, say) is noted in the audit log this often; so are refusals.
const NOTE_AGAIN: Duration = Duration::from_secs(60);
/// Files read for a checksum at the same time, all devices together.
const HASHING: usize = 2;
/// Most bytes of group entries in one answer, below [`wire::LARGE`].
const ANSWER_BYTES: usize = 20 << 20;
/// Longest name of an action in the audit log.
const MAX_ACTION: usize = 64;
/// Clock differences and coarse file times.
const MTIME_SLACK: Duration = Duration::from_secs(3);

fn quota(per_second: u32, burst: u32) -> Quota {
    let n = |v| NonZeroU32::new(v).unwrap_or(NonZeroU32::MIN);
    Quota::per_second(n(per_second)).allow_burst(n(burst))
}

struct PeerLimits {
    requests: DefaultDirectRateLimiter,
    fetches: Arc<Semaphore>,
    followers: Arc<Semaphore>,
}

pub(crate) struct Limits {
    /// Logs of unknown nodes looked at.
    pub introductions: DefaultDirectRateLimiter,
    /// Per device, not per connection: reconnecting gives no fresh allowance.
    peers: Mutex<HashMap<DeviceId, Arc<PeerLimits>>>,
    noted: LastTimes<(String, String)>,
    pub hashing: Arc<Semaphore>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            introductions: RateLimiter::direct(quota(1, 10)),
            peers: Mutex::default(),
            noted: Mutex::default(),
            hashing: Arc::new(Semaphore::new(HASHING)),
        }
    }
}

impl Limits {
    /// Files being sent to other devices right now.
    pub(crate) fn serving(&self) -> usize {
        lock(&self.peers)
            .values()
            .map(|p| FETCHES - p.fetches.available_permits())
            .sum()
    }

    fn of(&self, device: DeviceId) -> Arc<PeerLimits> {
        let mut peers = lock(&self.peers);
        let l = peers.entry(device).or_insert_with(|| {
            Arc::new(PeerLimits {
                requests: RateLimiter::direct(quota(PER_SECOND, BURST)),
                fetches: Arc::new(Semaphore::new(FETCHES)),
                followers: Arc::new(Semaphore::new(FOLLOWERS)),
            })
        });
        Arc::clone(l)
    }
}

/// BLAKE3 of finished files that had none, as long as they do not change.
pub(crate) type Hashes = Arc<Mutex<HashMap<(PathBuf, u64, SystemTime), String>>>;

/// Who asks.
struct Asker {
    device: Device,
    limits: Arc<PeerLimits>,
}

/// The role a request needs.
fn role_for(call: &Call) -> Role {
    match call {
        Call::Sync { .. } | Call::Push { .. } | Call::Capabilities => Role::ReceiveOnly,
        Call::SubmitJob { .. }
        | Call::Jobs
        | Call::Job { .. }
        | Call::Control { .. }
        | Call::JobEvents { .. }
        | Call::BlobInfo { .. }
        | Call::FetchBlob { .. }
        | Call::Channel { .. } => Role::Member,
    }
}

/// How a request appears in the audit log: its name, the download, and whether it only reads.
/// `None`: not worth a line (what devices ask each other all the time, and which says
/// nothing about downloads). A channel's name is the other device's text: only those that
/// are `known` here are written down.
fn note_for(call: &Call, known: impl Fn(&str) -> bool) -> Option<(String, Option<JobId>, bool)> {
    Some(match call {
        Call::Sync { .. } | Call::Push { .. } | Call::Capabilities => return None,
        Call::SubmitJob { .. } => ("submit".into(), None, false),
        Call::Jobs => ("list".into(), None, true),
        Call::Job { id } => ("status".into(), Some(*id), true),
        Call::Control { id, action } => (action.as_str().into(), Some(*id), false),
        Call::JobEvents { .. } => ("follow".into(), None, true),
        Call::BlobInfo { id } => ("file info".into(), Some(*id), true),
        Call::FetchBlob { id, .. } => ("fetch".into(), Some(*id), false),
        Call::Channel { name } if known(name) => (format!("channel {name}"), None, true),
        Call::Channel { .. } => ("unknown channel".into(), None, true),
    })
}

fn busy() -> Refusal {
    Refusal::new(RefusalCode::Busy, "too many requests; try again later")
}

fn internal(e: &dyn std::fmt::Display) -> Refusal {
    tracing::warn!(error = %e, "devices: request failed");
    Refusal::new(RefusalCode::Internal, "something went wrong there")
}

fn value<T: Serialize>(v: &T) -> Result<Value, Refusal> {
    serde_json::to_value(v).map_err(|e| internal(&e))
}

impl Inner {
    /// Answer the streams a device opens until the connection ends.
    pub async fn serve(self: Arc<Self>, pc: Arc<PeerConn>) {
        while let Ok((tx, rx)) = pc.conn.accept_bi().await {
            let (this, pc) = (Arc::clone(&self), Arc::clone(&pc));
            tokio::spawn(async move {
                // Broken streams are the other side's to notice.
                if let Err(e) = this.stream(&pc, tx, rx).await {
                    tracing::debug!(error = %e, "devices: stream ended early");
                }
            });
        }
    }

    async fn stream(
        self: Arc<Self>,
        pc: &PeerConn,
        mut tx: SendStream,
        mut rx: RecvStream,
    ) -> Result<(), MeshError> {
        let req: Request = tokio::time::timeout(FIRST_FRAME, recv(&mut rx, wire::REQUEST))
            .await
            .map_err(|_| MeshError::Protocol("no request".into()))??;
        let asker = match self.admit(pc, &req) {
            Ok(Some(a)) => a,
            // Out of the group since it connected. The connection is about to be closed, by
            // whoever wrote the removal down, once the device has been told.
            Ok(None) => {
                let m = "this device was taken out of the group";
                let refusal = Refusal::new(RefusalCode::Forbidden, m);
                return send(&mut tx, &Answer::Err(refusal)).await;
            }
            Err(refusal) => return send(&mut tx, &Answer::Err(refusal)).await,
        };
        let note = note_for(&req.call, |n| lock(&self.channels).contains_key(n));
        let mut outcome = self.carry_out(&asker, req.call, &mut tx).await;
        if let Some((action, job, reads)) = note {
            let (job, detail) = match &outcome {
                Ok(Done::Submitted(id, what, _)) => (Some(*id), what.clone()),
                Ok(_) => (job, String::new()),
                Err(r) => (job, r.message.clone()),
            };
            let ok = outcome.is_ok();
            // What could not be written down is not reported as fine.
            if let Err(e) = self.audit(&asker.device.name, &action, ok, reads, job, &detail) {
                outcome = Err(internal(&e));
            }
        }
        match outcome {
            Err(refusal) => send(&mut tx, &Answer::Err(refusal)).await?,
            Ok(Done::Answer(v) | Done::Submitted(_, _, v)) => {
                send(&mut tx, &Answer::Ok(v)).await?;
            }
            Ok(Done::Follow(mut events, _permit)) => {
                send(&mut tx, &Answer::Ok(Value::Null)).await?;
                loop {
                    let next = tokio::time::timeout(Duration::from_secs(15), events.next());
                    let frame = match next.await {
                        Ok(Some(f)) => f,
                        Ok(None) => break,
                        Err(_) => EventFrame::Ping,
                    };
                    // A role can change while it listens.
                    if !self.has_role(pc.device, Role::Member) {
                        break;
                    }
                    send(&mut tx, &frame).await?;
                }
            }
            Ok(Done::File(mut file, info, offset, _permit)) => {
                send(&mut tx, &Answer::Ok(value(&info).unwrap_or_default())).await?;
                let mut left = info.size - offset;
                let mut buf = vec![0u8; 256 << 10];
                while left > 0 {
                    let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                    let n = file.read(&mut buf[..want]).await?;
                    if n == 0 || !self.has_role(pc.device, Role::Member) {
                        // Shorter than it was, or no longer allowed: break off, never end
                        // the stream as if this were all.
                        let _ = tx.reset(close::BAD.into());
                        return Ok(());
                    }
                    tx.write_all(&buf[..n]).await?;
                    left -= n as u64;
                }
            }
            Ok(Done::Channel(handler)) => {
                send(&mut tx, &Answer::Ok(Value::Null)).await?;
                handler.accept(Channel::new(pc.device, tx, rx)).await;
                return Ok(());
            }
        }
        let _ = tx.finish();
        Ok(())
    }

    fn has_role(&self, device: DeviceId, role: Role) -> bool {
        lock(&self.state)
            .device(device)
            .is_some_and(|d| !d.removed && d.role >= role)
    }

    /// Whether the request may be looked at. `None`: the device is out of the group.
    fn admit(&self, pc: &PeerConn, req: &Request) -> Result<Option<Asker>, Refusal> {
        let found = lock(&self.state).device(pc.device).cloned();
        let Some(device) = found.filter(|d| !d.removed) else {
            return Ok(None);
        };
        let limits = self.limits.of(pc.device);
        let no = |r: Refusal| {
            let _ = self.audit(&device.name, "refused", false, true, None, &r.message);
            Err(r)
        };
        if req.v != wire::V {
            let m = "this device speaks another version; update NDM on both";
            return no(Refusal::new(RefusalCode::BadRequest, m));
        }
        if !pc.is_fresh(req) {
            let m = "a message was repeated or belongs to another connection";
            return no(Refusal::new(RefusalCode::Replay, m));
        }
        if limits.requests.check().is_err() {
            return no(busy());
        }
        Ok(Some(Asker { device, limits }))
    }

    async fn carry_out(
        self: &Arc<Self>,
        asker: &Asker,
        call: Call,
        tx: &mut SendStream,
    ) -> Result<Done, Refusal> {
        if asker.device.role < role_for(&call) {
            return Err(Refusal::new(
                RefusalCode::Forbidden,
                format!(
                    "{} has the role {} and may not do this; an admin can change it with `ndm devices role`",
                    asker.device.name, asker.device.role
                ),
            ));
        }
        let host = &self.host;
        let answer = match call {
            Call::Sync { have, addrs } => {
                self.take_addrs(addrs).map_err(|e| internal(&e))?;
                let (mut entries, want) = lock(&self.state)
                    .group
                    .as_ref()
                    .map(|g| (g.missing_from(&have), g.unknown(have)))
                    .unwrap_or_default();
                // The rest comes next time.
                entries.truncate(batch_len(&entries, ANSWER_BYTES));
                let addrs = self.known_addrs().map_err(|e| internal(&e))?;
                value(&SyncAnswer {
                    entries,
                    want,
                    addrs,
                })?
            }
            Call::Push { mut entries } => {
                entries.truncate(MAX_PER_MESSAGE);
                let from = asker.device.id();
                let taken = self.take_entries(from, entries).await;
                taken.map_err(|e| internal(&e))?;
                Value::Null
            }
            Call::Capabilities => value(&self.capabilities().await)?,
            Call::SubmitJob { job } => {
                let settings = self.settings();
                let folder = settings
                    .folder
                    .as_ref()
                    .map(PathBuf::from)
                    .or_else(|| host.download_folder())
                    .ok_or_else(|| {
                        Refusal::new(RefusalCode::Forbidden, "no folder is set for this")
                    })?;
                let what = job.source.display();
                let force = job.force;
                // Tests only have addresses of this computer to fetch from.
                let own = self.cfg.net == crate::MeshNet::Loopback;
                let request = policy::job_request(*job, &settings, &folder, own)?;
                let r = host.submit(request, force).await?;
                return Ok(Done::Submitted(r.job.id, what, value(&r)?));
            }
            Call::Jobs => value(&host.jobs().await?)?,
            Call::Job { id } => value(&host.job(id).await?)?,
            Call::Control { id, action } => value(&host.control(id, action).await?)?,
            Call::JobEvents { since } => {
                let permit = Arc::clone(&asker.limits.followers)
                    .try_acquire_owned()
                    .map_err(|_| busy())?;
                return Ok(Done::Follow(host.events(since), permit));
            }
            Call::BlobInfo { id } => value(&self.finished(id, tx).await?.1)?,
            Call::FetchBlob { id, blake3, offset } => {
                let permit = Arc::clone(&asker.limits.fetches)
                    .try_acquire_owned()
                    .map_err(|_| busy())?;
                let (mut file, info) = self.finished(id, tx).await?;
                if info.blake3 != blake3 || offset > info.size {
                    let m = "the file is not the one it was";
                    return Err(Refusal::new(RefusalCode::Conflict, m));
                }
                tokio::io::AsyncSeekExt::seek(&mut file, std::io::SeekFrom::Start(offset))
                    .await
                    .map_err(|e| internal(&e))?;
                return Ok(Done::File(file, info, offset, permit));
            }
            Call::Channel { name } => {
                let handler = lock(&self.channels).get(&name).cloned();
                return handler.map(Done::Channel).ok_or_else(|| {
                    let name: String = name.chars().take(MAX_ACTION).collect();
                    Refusal::new(RefusalCode::NotFound, format!("nothing handles {name:?}"))
                });
            }
        };
        Ok(Done::Answer(answer))
    }

    /// Open the file of a finished download, if it still is what was downloaded, and say what
    /// it is. Computing a missing checksum can take long: the other side is told to wait.
    async fn finished(
        &self,
        id: JobId,
        tx: &mut SendStream,
    ) -> Result<(tokio::fs::File, BlobInfo), Refusal> {
        let gone = |m: &str| Refusal::new(RefusalCode::NotFound, m);
        let f = self.host.finished_file(id).await?;
        let path = f.path.clone();
        let opened = tokio::task::spawn_blocking(move || open_plain(&path)).await;
        let Ok(Ok((file, meta))) = opened else {
            return Err(gone("the file is no longer where it was saved"));
        };
        let modified = meta.modified().map_err(|e| internal(&e))?;
        let finished = u64::try_from(f.finished_at_ms).unwrap_or(0);
        let finished = SystemTime::UNIX_EPOCH + Duration::from_millis(finished);
        if meta.len() != f.size || modified > finished + MTIME_SLACK {
            return Err(gone("the file was changed after it was downloaded"));
        }
        let name = f
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| gone("the file has no usable name"))?
            .to_owned();
        let key = (f.path.clone(), f.size, modified);
        let known = f.blake3.or_else(|| lock(&self.hashes).get(&key).cloned());
        let blake3 = if let Some(h) = known {
            h
        } else {
            let copy = file.try_clone().map_err(|e| internal(&e))?;
            let turn = Arc::clone(&self.limits.hashing).acquire_owned();
            let turn = patiently(turn, tx).await?.map_err(|e| internal(&e))?;
            let hashes = Arc::clone(&self.hashes);
            let work = tokio::task::spawn_blocking(move || {
                // The turn ends with the reading, also when nobody waits for it any more.
                let _turn = turn;
                // Somebody may have read it while this one waited.
                if let Some(h) = lock(&hashes).get(&key) {
                    return Ok(h.clone());
                }
                let digest = hash(copy)?;
                lock(&hashes).insert(key, digest.clone());
                Ok::<_, std::io::Error>(digest)
            });
            let done = patiently(work, tx).await?;
            done.map_err(|e| internal(&e))?.map_err(|e| internal(&e))?
        };
        let info = BlobInfo {
            name,
            size: f.size,
            blake3,
        };
        Ok((tokio::fs::File::from_std(file), info))
    }

    // -------------------------------------------------------------- audit log

    /// Write a line to the audit log. Refusals and repeated reading are thinned out.
    pub(crate) fn audit(
        &self,
        device: &str,
        action: &str,
        allowed: bool,
        reads: bool,
        job: Option<JobId>,
        detail: &str,
    ) -> Result<(), MeshError> {
        let action: String = action.chars().take(MAX_ACTION).collect();
        if reads || !allowed {
            let key = (device.to_owned(), format!("{action} {allowed} {job:?}"));
            let mut noted = lock(&self.limits.noted);
            noted.retain(|_, at| at.elapsed() < NOTE_AGAIN);
            // Full of different things within a minute: enough was written down.
            if noted.contains_key(&key) || noted.len() >= 1000 {
                return Ok(());
            }
            noted.insert(key, Instant::now());
        }
        let line = serde_json::to_string(&DeviceLogEntry {
            at_ms: 0,
            device: device.to_owned(),
            action,
            allowed,
            job_id: None,
            detail: detail.chars().take(500).collect(),
        })?;
        Ok(self.store.log_mesh(job, &line)?)
    }

    /// The same for someone who is not (or no longer) in the group: one line a minute for all.
    pub fn audit_stranger(&self, conn: &Connection, action: &str, why: &str) {
        let from = conn
            .paths()
            .iter()
            .next()
            .map_or_else(String::new, |p| format!(" from {:?}", p.remote_addr()));
        let detail = format!("{}{from}: {why}", conn.remote_id());
        if let Err(e) = self.audit("unknown device", action, false, true, None, &detail) {
            tracing::warn!(error = %e, "devices: audit log");
        }
    }
}

/// Wait for `f`, telling the other side every few seconds that this takes longer.
async fn patiently<T>(f: impl Future<Output = T>, tx: &mut SendStream) -> Result<T, Refusal> {
    tokio::pin!(f);
    loop {
        match tokio::time::timeout(Duration::from_secs(3), &mut f).await {
            Ok(r) => return Ok(r),
            Err(_) => send(tx, &Answer::Wait).await.map_err(|e| internal(&e))?,
        }
    }
}

/// What a request led to.
enum Done {
    Answer(Value),
    /// A download was started or found: its id, what it is, the answer.
    Submitted(JobId, String, Value),
    Follow(
        futures::stream::BoxStream<'static, EventFrame>,
        OwnedSemaphorePermit,
    ),
    File(tokio::fs::File, BlobInfo, u64, OwnedSemaphorePermit),
    Channel(Arc<dyn crate::ChannelHandler>),
}

/// Open a regular file, not a link to one: whoever replaced a download by a link must not
/// get something else sent.
fn open_plain(path: &Path) -> std::io::Result<(std::fs::File, std::fs::Metadata)> {
    let not = || std::io::Error::other("not a regular file");
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(not());
    }
    let file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    if meta.is_file() {
        Ok((file, meta))
    } else {
        Err(not())
    }
}

fn hash(file: std::fs::File) -> std::io::Result<String> {
    use std::io::{Seek as _, SeekFrom};
    let mut file = file;
    let mut h = blake3::Hasher::new();
    h.update_reader(&file)?;
    // The handle shares its position with the one that is sent from.
    file.seek(SeekFrom::Start(0))?;
    Ok(h.finalize().to_hex().to_string())
}
