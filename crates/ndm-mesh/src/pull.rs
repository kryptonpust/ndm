//! Copying a finished file from another device.
//!
//! The other device says name, size and BLAKE3 first; the bytes go into a hidden part file
//! whose name holds the download's id and that BLAKE3. After an interruption (of the network,
//! or of either daemon) the part is read again and continued from its end; at the end the
//! whole file must have the BLAKE3, or it is thrown away. The rest of a file that has changed
//! over there is never added to the old beginning.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ndm_engine::filename::{sanitise, unique_path};
use ndm_proto::{FetchState, FetchView};
use ndm_types::JobId;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::group::Device;
use crate::identity::DeviceId;
use crate::mesh::Inner;
use crate::wire::{BlobInfo, Call, RefusalCode};
use crate::{Mesh, MeshError, lock};

/// Give up after this long without a single new byte.
const PATIENCE: Duration = Duration::from_secs(120);
/// A connection that delivers nothing for this long is dropped and made again.
const STALL: Duration = Duration::from_secs(30);
/// Finished copies remembered for [`Mesh::fetches`].
const KEEP: usize = 50;

pub(crate) struct Pull {
    view: Mutex<FetchView>,
    dir: PathBuf,
    order: Instant,
    stop: CancellationToken,
}

impl Pull {
    fn set(&self, f: impl FnOnce(&mut FetchView)) {
        f(&mut lock(&self.view));
    }

    /// Wait for `f`, but not longer than until the person stops the copy. Only waiting is
    /// broken off like this, never work on the part file: a write that is still under way
    /// when the next try opens the file would end up in the middle of it.
    async fn unless_stopped<T>(&self, f: impl Future<Output = T>) -> Result<T, MeshError> {
        tokio::select! {
            () = self.stop.cancelled() => Err(MeshError::Input("stopped".into())),
            r = f => Ok(r),
        }
    }

    fn is_running(&self) -> bool {
        matches!(
            lock(&self.view).state,
            FetchState::Connecting | FetchState::Transferring
        )
    }
}

impl Mesh {
    /// Copy the file of a finished download from `device` into `dir` (absolute). Returns at
    /// once; follow [`Mesh::fetch_state`]. Asking again for a copy that is running returns it;
    /// for one that broke off, continues it.
    pub fn fetch(&self, device: DeviceId, job: JobId, dir: &Path) -> Result<FetchView, MeshError> {
        if !dir.is_absolute() {
            return Err(MeshError::Input(
                "the folder must be an absolute path".into(),
            ));
        }
        let inner = &self.inner;
        let device = self
            .members()
            .into_iter()
            .find(|d| d.id() == device)
            .ok_or_else(|| MeshError::NotFound("there is no such device".into()))?;
        let mut pulls = lock(&inner.pulls);
        let same = pulls.values().find(|p| {
            let v = lock(&p.view);
            v.job_id == job && v.device == device.id().to_string() && p.dir == dir
        });
        if let Some(p) = same.filter(|p| p.is_running()) {
            return Ok(lock(&p.view).clone());
        }
        let id = hex::encode(crate::random::<8>()?);
        let pull = Arc::new(Pull {
            view: Mutex::new(FetchView {
                id: id.clone(),
                device: device.id().to_string(),
                job_id: job,
                state: FetchState::Connecting,
                name: String::new(),
                size: None,
                bytes_done: 0,
                resumed_from: 0,
                blake3: None,
                path: None,
                error: None,
            }),
            dir: dir.to_path_buf(),
            order: Instant::now(),
            stop: inner.stopping.child_token(),
        });
        while pulls.len() >= KEEP {
            let oldest = pulls
                .iter()
                .filter(|(_, p)| !p.is_running())
                .min_by_key(|(_, p)| p.order)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => pulls.remove(&k),
                None => {
                    return Err(MeshError::Refused(
                        "too many copies at the same time".into(),
                    ));
                }
            };
        }
        pulls.insert(id, Arc::clone(&pull));
        drop(pulls);
        let view = lock(&pull.view).clone();
        tokio::spawn(Arc::clone(inner).pull(pull, device, job));
        Ok(view)
    }

    /// How a copy is doing.
    pub fn fetch_state(&self, id: &str) -> Option<FetchView> {
        lock(&self.inner.pulls)
            .get(id)
            .map(|p| lock(&p.view).clone())
    }

    /// The copies of this run of the daemon, newest first.
    pub fn fetches(&self) -> Vec<FetchView> {
        let mut all: Vec<_> = lock(&self.inner.pulls).values().cloned().collect();
        all.sort_by_key(|p| std::cmp::Reverse(p.order));
        all.iter().map(|p| lock(&p.view).clone()).collect()
    }

    /// Stop a copy. What is there stays, for the next time.
    pub fn stop_fetch(&self, id: &str) -> bool {
        lock(&self.inner.pulls)
            .get(id)
            .map(|p| p.stop.cancel())
            .is_some()
    }
}

/// A part file with the hash of what is in it.
struct Part {
    path: PathBuf,
    file: std::fs::File,
    hash: blake3::Hasher,
    len: u64,
}

impl Part {
    /// Open the part of this very file, reading what is there. Parts of earlier versions of
    /// it are removed.
    fn open(dir: &Path, job: JobId, info: &BlobInfo) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let prefix = format!(".ndm-{job}-");
        // `blake3` was checked to be hex; half of it names the version well enough.
        let name = format!("{prefix}{}.part", &info.blake3[..32]);
        for e in std::fs::read_dir(dir)?.flatten() {
            let n = e.file_name();
            let n = n.to_string_lossy();
            if n.starts_with(&prefix) && n.ends_with(".part") && n != name.as_str() {
                let _ = std::fs::remove_file(e.path());
            }
        }
        let path = dir.join(name);
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&path)?;
        // Another daemon copying the same thing to the same place? Or only this one's last
        // attempt, which was broken off and finishes its last write.
        let until = Instant::now() + Duration::from_secs(5);
        while file.try_lock().is_err() {
            if Instant::now() > until {
                let m = "another copy of this file is under way";
                return Err(std::io::Error::other(m));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let mut len = file.metadata()?.len();
        let mut hash = blake3::Hasher::new();
        if len > info.size {
            file.set_len(0)?;
            len = 0;
        } else {
            hash.update_reader(std::io::Read::by_ref(&mut file).take(len))?;
        }
        let free = fs4::available_space(dir)?;
        if info.size - len > free {
            return Err(std::io::Error::new(
                std::io::ErrorKind::StorageFull,
                format!(
                    "{} bytes needed, {free} free in {}",
                    info.size - len,
                    dir.display()
                ),
            ));
        }
        Ok(Self {
            path,
            file,
            hash,
            len,
        })
    }

    fn add(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.file.write_all(bytes)?;
        self.hash.update(bytes);
        self.len += bytes.len() as u64;
        Ok(())
    }

    /// Give the finished file its name, next to others of the same name.
    fn finish(self, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
        self.file.sync_all()?;
        drop(self.file);
        let to = unique_path(&dir.join(name));
        std::fs::rename(&self.path, &to)?;
        Ok(to)
    }
}

/// Run file work without holding up the runtime.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T, MeshError> {
    let r = tokio::task::spawn_blocking(f).await;
    Ok(r.map_err(|e| MeshError::Protocol(e.to_string()))??)
}

/// Whether trying again may help.
fn may_pass(e: &MeshError) -> bool {
    match e {
        MeshError::Network(_) | MeshError::Offline { .. } => true,
        // `Conflict`: the file is another one now; the next try starts with that.
        MeshError::Remote { refusal, .. } => {
            matches!(refusal.code, RefusalCode::Busy | RefusalCode::Conflict)
        }
        _ => false,
    }
}

impl Inner {
    async fn pull(self: Arc<Self>, pull: Arc<Pull>, device: Device, job: JobId) {
        let done = match self.pull_all(&pull, &device, job).await {
            Err(_) if pull.stop.is_cancelled() => None,
            r => Some(r),
        };
        pull.set(|v| match done {
            None => v.state = FetchState::Stopped,
            Some(Ok(path)) => {
                v.state = FetchState::Done;
                v.path = Some(path.to_string_lossy().into_owned());
            }
            Some(Err(e)) => {
                v.state = FetchState::Failed;
                v.error = Some(e.to_string());
            }
        });
    }

    async fn pull_all(
        self: &Arc<Self>,
        pull: &Pull,
        device: &Device,
        job: JobId,
    ) -> Result<PathBuf, MeshError> {
        let mut wait = Duration::from_millis(500);
        let mut best = 0;
        let mut progress = Instant::now();
        let mut spoiled = false;
        loop {
            let e = match self.pull_once(pull, device, job).await {
                Ok(Some(path)) => return Ok(path),
                Ok(None) if !std::mem::replace(&mut spoiled, true) => {
                    tracing::warn!(%job, "devices: a copied file was damaged; copying it again");
                    continue;
                }
                Ok(None) => {
                    return Err(MeshError::Crypto(
                        "the copied file does not have the checksum it should have".into(),
                    ));
                }
                Err(e) => e,
            };
            let now = lock(&pull.view).bytes_done;
            if now > best {
                best = now;
                progress = Instant::now();
                wait = Duration::from_millis(500);
            }
            if pull.stop.is_cancelled() || !may_pass(&e) || progress.elapsed() > PATIENCE {
                return Err(e);
            }
            tracing::debug!(%job, error = %e, "devices: copy interrupted; trying again");
            pull.set(|v| v.state = FetchState::Connecting);
            pull.unless_stopped(tokio::time::sleep(wait)).await?;
            wait = (wait * 2).min(Duration::from_secs(10));
        }
    }

    /// One connection's worth. `None`: complete, but not what it should be (and removed).
    async fn pull_once(
        self: &Arc<Self>,
        pull: &Pull,
        device: &Device,
        job: JobId,
    ) -> Result<Option<PathBuf>, MeshError> {
        let ask = self.call(device.id(), Call::BlobInfo { id: job });
        let (v, ..) = pull.unless_stopped(ask).await??;
        let info: BlobInfo = serde_json::from_value(v)?;
        // The other device chooses the name, not the place.
        let name = sanitise(&info.name)
            .ok_or_else(|| MeshError::Protocol("the file has no usable name".into()))?;
        if info.blake3.len() != 64 || !info.blake3.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(MeshError::Protocol("not a checksum".into()));
        }
        let (dir, i) = (pull.dir.clone(), info.clone());
        let mut part = blocking(move || Part::open(&dir, job, &i)).await?;
        let from = part.len;
        pull.set(|v| {
            v.name.clone_from(&name);
            v.size = Some(info.size);
            v.blake3 = Some(info.blake3.clone());
            v.bytes_done = from;
            v.resumed_from = from;
        });
        if from < info.size {
            let call = Call::FetchBlob {
                id: job,
                blake3: info.blake3.clone(),
                offset: from,
            };
            let (_, _tx, mut rx) = pull.unless_stopped(self.call(device.id(), call)).await??;
            pull.set(|v| v.state = FetchState::Transferring);
            while part.len < info.size {
                let left = usize::try_from(info.size - part.len).unwrap_or(usize::MAX);
                let next = tokio::time::timeout(STALL, rx.read_chunk(left.min(1 << 20)));
                let chunk = pull
                    .unless_stopped(next)
                    .await?
                    .map_err(|_| MeshError::Network("the other device stopped sending".into()))??
                    .ok_or_else(|| MeshError::Network("the copy broke off".into()))?;
                // Short writes into the page cache; a slow disk holds up this task only
                // as long as one chunk takes.
                part = blocking(move || part.add(&chunk).map(|()| part)).await?;
                pull.set(|v| v.bytes_done = part.len);
            }
        }
        if part.hash.finalize().to_hex().as_str() != info.blake3 {
            let _ = std::fs::remove_file(&part.path);
            return Ok(None);
        }
        let dir = pull.dir.clone();
        blocking(move || part.finish(&dir, &name)).await.map(Some)
    }
}
