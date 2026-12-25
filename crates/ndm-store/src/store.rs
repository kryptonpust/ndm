use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use ndm_types::{JobId, JobRequest, JobState, Receipt, RequestKey, Resolved};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::error::StoreError;
use crate::migrations::migrations;

/// Handle to the job database. Cheap to clone; all clones share one connection.
#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
    /// `<db>.lock` path; `None` for in-memory stores.
    lock_path: Option<std::path::PathBuf>,
    /// The held driver lock, shared by clones.
    driver_lock: Arc<Mutex<Option<std::fs::File>>>,
}

/// A persisted job.
#[derive(Debug, Clone, PartialEq)]
pub struct JobRecord {
    /// Job id.
    pub id: JobId,
    /// Idempotency key.
    pub key: RequestKey,
    /// The original request.
    pub request: JobRequest,
    /// Current state.
    pub state: JobState,
    /// What the resolve step learned, once known.
    pub resolved: Option<Resolved>,
    /// Creation time (unix ms).
    pub created_at_ms: i64,
    /// Last change (unix ms).
    pub updated_at_ms: i64,
}

/// One byte range of a job: `[start, end)`, of which the first `done` bytes
/// are written and flushed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentRecord {
    /// First byte of the range.
    pub start: u64,
    /// One past the last byte.
    pub end: u64,
    /// Bytes completed from `start`.
    pub done: u64,
}

/// An audit-log entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRecord {
    /// Monotonic id.
    pub id: i64,
    /// Job the event is about, if any.
    pub job_id: Option<String>,
    /// Unix milliseconds.
    pub ts_ms: i64,
    /// Short kind, e.g. `state`.
    pub kind: String,
    /// Free-form detail.
    pub detail: String,
}

/// How long to wait for another process that has the database.
const BUSY: std::time::Duration = std::time::Duration::from_secs(5);

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// Current time in unix milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// A folder that is new is for this user alone. One that exists is left as it is: it
/// may be shared on purpose.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// The DB may hold per-job cookies (see `JobRequest::cookies`): keep it private to the
/// user. Done before SQLite opens it, which gives its `-wal` and `-shm` the same mode.
#[cfg(unix)]
fn keep_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    for suffix in ["", "-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        // Missing ones, and those of another user, stay as they are.
        let _ = std::fs::set_permissions(name, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(not(unix))]
fn keep_private(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

pub(crate) fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

pub(crate) fn to_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

/// Allowed state changes. Terminal states are final, except that a failed or
/// cancelled job may be re-queued explicitly (retry).
fn transition_allowed(from: &JobState, to: &JobState) -> bool {
    match from {
        JobState::Done => false,
        JobState::Failed(_) | JobState::Cancelled => matches!(to, JobState::Queued),
        _ => true,
    }
}

impl Store {
    /// Open (creating if needed) the database at `path`, enable WAL and run migrations.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(dir) = path.parent() {
            create_private_dir(dir)?;
        }
        keep_private(path)?;
        // SQLite does not wait its turn for everything that sets up a new database.
        let give_up = std::time::Instant::now() + BUSY;
        let mut store = loop {
            match Self::init(Connection::open(path)?) {
                Err(e) if must_wait(&e) && std::time::Instant::now() < give_up => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                r => break r?,
            }
        };
        let mut lock = path.as_os_str().to_owned();
        lock.push(".lock");
        store.lock_path = Some(lock.into());
        Ok(store)
    }

    /// Claim the right to *drive* this store (run jobs). At most one process
    /// can hold it; it is an advisory file lock on `<db>.lock`, released when
    /// the last clone of the store is dropped or the process dies (even by
    /// SIGKILL). Idempotent for clones of the same store. Read-only use
    /// (`list_jobs`, ...) needs no lock. In-memory stores always succeed.
    pub fn acquire_driver_lock(&self) -> Result<(), StoreError> {
        use fs4::FileExt;
        let Some(path) = &self.lock_path else {
            return Ok(());
        };
        let mut held = self.driver_lock.lock().map_err(|_| StoreError::Poisoned)?;
        if held.is_some() {
            return Ok(());
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .read(true)
            .open(path)?;
        match FileExt::try_lock(&file) {
            Ok(()) => {}
            Err(fs4::TryLockError::WouldBlock) => {
                return Err(StoreError::Locked(path.display().to_string()));
            }
            Err(fs4::TryLockError::Error(e)) => return Err(e.into()),
        }
        // Informational only: who holds it.
        let _ = file.set_len(0);
        let _ =
            std::io::Write::write_all(&mut &file, format!("{}\n", std::process::id()).as_bytes());
        *held = Some(file);
        Ok(())
    }

    /// An in-memory database (tests).
    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self, StoreError> {
        conn.busy_timeout(BUSY)?;
        // `journal_mode` returns a row, so use query_row. In-memory DBs answer "memory".
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // What is deleted may have been a login: overwrite it.
        conn.pragma_update(None, "secure_delete", "ON")?;
        migrate(&mut conn)?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            lock_path: None,
            driver_lock: Arc::new(Mutex::new(None)),
        };
        // A process that was killed leaves its write-ahead log behind.
        store.sweep()?;
        Ok(store)
    }

    /// Empty the write-ahead log. What was deleted is overwritten in the database itself
    /// (`secure_delete`), but the log keeps earlier copies of its pages until it is emptied.
    /// If another process reads just now, what is left goes with the next sweep.
    pub fn sweep(&self) -> Result<(), StoreError> {
        let conn = self.lock()?;
        // Not worth waiting for: everybody else would wait for this connection.
        conn.busy_timeout(std::time::Duration::ZERO)?;
        let swept = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        conn.busy_timeout(BUSY)?;
        match swept {
            Err(e) if !is_busy(&e) => Err(e.into()),
            _ => Ok(()),
        }
    }

    pub(crate) fn lock(&self) -> Result<MutexGuard<'_, Connection>, StoreError> {
        self.conn.lock().map_err(|_| StoreError::Poisoned)
    }

    /// Insert a new job in `Queued` state.
    pub fn insert_job(&self, req: &JobRequest) -> Result<JobRecord, StoreError> {
        let id = JobId::new();
        let key = RequestKey::of(req);
        let now = now_ms();
        let state = JobState::Queued;
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO jobs (id, request_key, request_json, state, state_json, priority,
                               created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![
                id.to_string(),
                key.as_str(),
                serde_json::to_string(req)?,
                state.tag(),
                serde_json::to_string(&state)?,
                req.policy.priority,
                now
            ],
        )?;
        log_event(&tx, Some(id), "state", state.tag())?;
        tx.commit()?;
        Ok(JobRecord {
            id,
            key,
            request: req.clone(),
            state,
            resolved: None,
            created_at_ms: now,
            updated_at_ms: now,
        })
    }

    /// Change the speed caps of a job (`None` = no cap). Only the stored
    /// policy changes; the engine applies it to a running job.
    pub fn set_job_limits(
        &self,
        id: JobId,
        down: Option<u64>,
        up: Option<u64>,
    ) -> Result<JobRecord, StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut job = get_job_on(&tx, id)?;
        job.request.policy.max_bytes_per_sec = down;
        job.request.policy.max_up_bytes_per_sec = up;
        tx.execute(
            "UPDATE jobs SET request_json = ?2, updated_at_ms = ?3 WHERE id = ?1",
            params![
                id.to_string(),
                serde_json::to_string(&job.request)?,
                now_ms()
            ],
        )?;
        log_event(&tx, Some(id), "limits", "")?;
        tx.commit()?;
        job.updated_at_ms = now_ms();
        Ok(job)
    }

    /// Hold a job to at most `max` bytes (`Policy::max_file_bytes`); a lower limit it
    /// already has stays.
    pub fn lower_max_file_bytes(&self, id: JobId, max: u64) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut job = get_job_on(&tx, id)?;
        if job.request.policy.max_file_bytes.is_some_and(|m| m <= max) {
            return Ok(());
        }
        job.request.policy.max_file_bytes = Some(max);
        tx.execute(
            "UPDATE jobs SET request_json = ?2, updated_at_ms = ?3 WHERE id = ?1",
            params![
                id.to_string(),
                serde_json::to_string(&job.request)?,
                now_ms()
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Remember whether a job's file is wanted from the front (`Policy::play_early`).
    pub fn set_play_early(&self, id: JobId, on: bool) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut job = get_job_on(&tx, id)?;
        job.request.policy.play_early = on;
        tx.execute(
            "UPDATE jobs SET request_json = ?2, updated_at_ms = ?3 WHERE id = ?1",
            params![
                id.to_string(),
                serde_json::to_string(&job.request)?,
                now_ms()
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Remember whether other devices may help with a job (`Policy::together`). `false`: it
    /// was so already. Otherwise, why nobody helped so far is forgotten.
    pub fn set_helpers(
        &self,
        id: JobId,
        together: Option<ndm_types::Together>,
    ) -> Result<bool, StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut job = get_job_on(&tx, id)?;
        if job.request.policy.together == together {
            return Ok(false);
        }
        job.request.policy.together = together;
        if let Some(r) = &mut job.resolved
            && let Some(t) = &mut r.together
            && t.note.take().is_some()
        {
            tx.execute(
                "UPDATE jobs SET resolved_json = ?2 WHERE id = ?1",
                params![id.to_string(), serde_json::to_string(r)?],
            )?;
        }
        tx.execute(
            "UPDATE jobs SET request_json = ?2, updated_at_ms = ?3 WHERE id = ?1",
            params![
                id.to_string(),
                serde_json::to_string(&job.request)?,
                now_ms()
            ],
        )?;
        log_event(&tx, Some(id), "helpers", "")?;
        tx.commit()?;
        Ok(true)
    }

    /// Put back a finished job that was just deleted (undo): the same id, request,
    /// timestamps and receipt. Fails if the id is in use.
    pub fn restore_finished_job(
        &self,
        job: &JobRecord,
        receipt: &Receipt,
    ) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let resolved = job
            .resolved
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        tx.execute(
            "INSERT INTO jobs (id, request_key, request_json, state, state_json, priority,
                               resolved_json, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, 'done', ?4, ?5, ?6, ?7, ?8)",
            params![
                job.id.to_string(),
                job.key.as_str(),
                serde_json::to_string(&job.request)?,
                serde_json::to_string(&JobState::Done)?,
                job.request.policy.priority,
                resolved,
                job.created_at_ms,
                job.updated_at_ms
            ],
        )?;
        tx.execute(
            "INSERT INTO receipts (job_id, receipt_json, created_at_ms) VALUES (?1, ?2, ?3)",
            params![
                job.id.to_string(),
                serde_json::to_string(receipt)?,
                now_ms()
            ],
        )?;
        log_event(&tx, Some(job.id), "restored", "")?;
        tx.commit()?;
        Ok(())
    }

    /// Fetch one job.
    pub fn get_job(&self, id: JobId) -> Result<JobRecord, StoreError> {
        let conn = self.lock()?;
        get_job_on(&conn, id)
    }

    /// All jobs, newest first.
    pub fn list_jobs(&self) -> Result<Vec<JobRecord>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "{JOB_SELECT} ORDER BY created_at_ms DESC, rowid DESC"
        ))?;
        let rows = stmt.query_map([], read_job_row)?;
        rows.map(|r| r?.into_record()).collect()
    }

    /// Forget a job entirely: its segments, hash checkpoint and receipt go
    /// with it (cascade), and its link is no longer known from the index of
    /// the cache either. The audit log keeps that something happened, not the
    /// details. Files on disk are the caller's business.
    pub fn delete_job(&self, id: JobId) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let job = get_job_on(&tx, id)?;
        let key = ndm_types::source_key(&job.request.source);
        // A torrent has one row per file, `key:index`. Another job for the same link only
        // loses a shortcut.
        tx.execute(
            "DELETE FROM sources WHERE source_key = ?1 OR source_key LIKE ?1 || ':%'",
            [key],
        )?;
        tx.execute(BLANK_EVENTS_OF_JOB, [id.to_string()])?;
        log_event(&tx, Some(id), "deleted", "")?;
        let n = tx.execute("DELETE FROM jobs WHERE id = ?1", [id.to_string()])?;
        if n == 0 {
            return Err(StoreError::NotFound(id));
        }
        tx.commit()?;
        drop(conn);
        self.sweep()
    }

    /// The most recent job for a request key (idempotency lookup).
    pub fn latest_job_for_key(&self, key: &RequestKey) -> Result<Option<JobRecord>, StoreError> {
        let conn = self.lock()?;
        let raw = conn
            .query_row(
                &format!("{JOB_SELECT} WHERE request_key = ?1 ORDER BY created_at_ms DESC, rowid DESC LIMIT 1"),
                [key.as_str()],
                read_job_row,
            )
            .optional()?;
        raw.map(RawJob::into_record).transpose()
    }

    /// Jobs a fresh process should pick up: queued, paused, waiting, or in a working
    /// state (which can only mean the previous process died mid-job).
    pub fn resumable_jobs(&self) -> Result<Vec<JobRecord>, StoreError> {
        Ok(self
            .list_jobs()?
            .into_iter()
            .filter(|j| {
                matches!(
                    j.state,
                    JobState::Queued | JobState::Paused | JobState::Waiting(_)
                ) || j.state.is_in_flight()
            })
            .collect())
    }

    /// Persist a state change atomically (state row + audit event).
    pub fn set_state(&self, id: JobId, to: &JobState) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let current = get_job_on(&tx, id)?.state;
        if !transition_allowed(&current, to) {
            return Err(StoreError::InvalidTransition {
                job: id,
                from: current.tag(),
                to: to.tag(),
            });
        }
        tx.execute(
            "UPDATE jobs SET state = ?2, state_json = ?3, updated_at_ms = ?4 WHERE id = ?1",
            params![
                id.to_string(),
                to.tag(),
                serde_json::to_string(to)?,
                now_ms()
            ],
        )?;
        log_event(&tx, Some(id), "state", &serde_json::to_string(to)?)?;
        tx.commit()?;
        Ok(())
    }

    /// Persist a *fresh* resolution and drop every old segment in the same
    /// transaction. A crash can therefore never leave new validators next to
    /// segment counts that belong to an older version of the file: without
    /// segments the next run replans from zero.
    pub fn save_fresh_resolution(&self, id: JobId, resolved: &Resolved) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let n = tx.execute(
            "UPDATE jobs SET resolved_json = ?2, updated_at_ms = ?3 WHERE id = ?1",
            params![id.to_string(), serde_json::to_string(resolved)?, now_ms()],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(id));
        }
        tx.execute("DELETE FROM segments WHERE job_id = ?1", [id.to_string()])?;
        tx.execute(
            "DELETE FROM hash_checkpoints WHERE job_id = ?1",
            [id.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Replace all segments of a job (initial plan, or restart from zero).
    pub fn replace_segments(&self, id: JobId, segs: &[SegmentRecord]) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM segments WHERE job_id = ?1", [id.to_string()])?;
        for s in segs {
            insert_segment(&tx, id, s)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// A checkpoint plus the frontier-hasher state, in one transaction. The
    /// hasher state must cover no more than the contiguous prefix of `segs`
    /// (`hash.0 <= frontier(segs)`), which the caller guarantees; the store
    /// rejects obviously inconsistent input as a safety net.
    pub fn checkpoint_with_hash(
        &self,
        id: JobId,
        segs: &[SegmentRecord],
        hash: Option<(u64, &[u8])>,
    ) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM segments WHERE job_id = ?1", [id.to_string()])?;
        for s in segs {
            insert_segment(&tx, id, s)?;
        }
        if let Some((offset, state)) = hash {
            let frontier = contiguous_prefix(segs);
            if offset <= frontier {
                tx.execute(
                    "INSERT INTO hash_checkpoints (job_id, offset, state) VALUES (?1, ?2, ?3)
                     ON CONFLICT(job_id) DO UPDATE SET offset = excluded.offset,
                                                       state = excluded.state
                     WHERE excluded.offset >= hash_checkpoints.offset",
                    params![id.to_string(), to_i64(offset), state],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The saved frontier-hasher state of a job: `(offset, opaque state)`.
    pub fn load_hash_checkpoint(&self, id: JobId) -> Result<Option<(u64, Vec<u8>)>, StoreError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                "SELECT offset, state FROM hash_checkpoints WHERE job_id = ?1",
                [id.to_string()],
                |r| Ok((to_u64(r.get(0)?), r.get(1)?)),
            )
            .optional()?)
    }

    /// Forget the hasher state (the job restarts from zero).
    pub fn clear_hash_checkpoint(&self, id: JobId) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM hash_checkpoints WHERE job_id = ?1",
            [id.to_string()],
        )?;
        Ok(())
    }

    /// Load the segments of a job ordered by start.
    pub fn load_segments(&self, id: JobId) -> Result<Vec<SegmentRecord>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT start, \"end\", done FROM segments WHERE job_id = ?1 ORDER BY start",
        )?;
        let rows = stmt.query_map([id.to_string()], |r| {
            Ok(SegmentRecord {
                start: to_u64(r.get(0)?),
                end: to_u64(r.get(1)?),
                done: to_u64(r.get(2)?),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Write a full checkpoint of the segment table in one transaction.
    ///
    /// Callers must have flushed (`fdatasync`) the file ranges first, so the DB
    /// never claims bytes that are not on disk.
    pub fn checkpoint_segments(&self, id: JobId, segs: &[SegmentRecord]) -> Result<(), StoreError> {
        // The set of segments changes through splits, so a checkpoint is a
        // full replace; the table is tiny (tens of rows).
        self.replace_segments(id, segs)
    }

    /// Finish a job: store the receipt, mark `Done`, drop the segments, forget its login,
    /// log it — all in one transaction.
    pub fn finish_job(&self, receipt: &Receipt) -> Result<(), StoreError> {
        let id = receipt.job_id;
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let JobRecord {
            state: current,
            mut request,
            ..
        } = get_job_on(&tx, id)?;
        if !transition_allowed(&current, &JobState::Done) {
            return Err(StoreError::InvalidTransition {
                job: id,
                from: current.tag(),
                to: "done",
            });
        }
        // Only a download that may go on needs it.
        request.cookies = ndm_types::Cookies::default();
        // Nor does the list need to know which page it was found on.
        request.headers.retain(|(name, _)| {
            !ndm_types::is_secret_header(name) && !name.eq_ignore_ascii_case("referer")
        });
        let now = now_ms();
        tx.execute(
            "INSERT OR REPLACE INTO receipts (job_id, receipt_json, created_at_ms)
             VALUES (?1, ?2, ?3)",
            params![id.to_string(), serde_json::to_string(receipt)?, now],
        )?;
        tx.execute("DELETE FROM segments WHERE job_id = ?1", [id.to_string()])?;
        tx.execute(
            "DELETE FROM hash_checkpoints WHERE job_id = ?1",
            [id.to_string()],
        )?;
        tx.execute(
            "UPDATE jobs SET state = 'done', state_json = ?2, updated_at_ms = ?3, request_json = ?4
             WHERE id = ?1",
            params![
                id.to_string(),
                serde_json::to_string(&JobState::Done)?,
                now,
                serde_json::to_string(&request)?
            ],
        )?;
        log_event(&tx, Some(id), "state", "done")?;
        tx.commit()?;
        Ok(())
    }

    /// Replace the stored receipt of a finished job (used to add the publisher
    /// check afterwards). Fails with `NotFound` when the job has no receipt.
    pub fn update_receipt(&self, receipt: &Receipt) -> Result<(), StoreError> {
        let conn = self.lock()?;
        let n = conn.execute(
            "UPDATE receipts SET receipt_json = ?2 WHERE job_id = ?1",
            params![receipt.job_id.to_string(), serde_json::to_string(receipt)?],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(receipt.job_id));
        }
        Ok(())
    }

    /// Fetch the receipt of a finished job.
    pub fn get_receipt(&self, id: JobId) -> Result<Option<Receipt>, StoreError> {
        let conn = self.lock()?;
        let json: Option<String> = conn
            .query_row(
                "SELECT receipt_json FROM receipts WHERE job_id = ?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    /// Save what a torrent job contains and has selected. `metainfo` (the
    /// `.torrent` bytes) is only replaced when given.
    pub fn put_torrent_state(
        &self,
        id: JobId,
        state: &ndm_types::torrent::TorrentJobState,
        metainfo: Option<&[u8]>,
    ) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO torrent_jobs (job_id, state_json, metainfo) VALUES (?1, ?2, ?3)
             ON CONFLICT(job_id) DO UPDATE SET state_json = ?2,
                 metainfo = COALESCE(?3, metainfo)",
            params![id.to_string(), serde_json::to_string(state)?, metainfo],
        )?;
        Ok(())
    }

    /// Change the selected files of a torrent job in one transaction, and with `first`
    /// also which come first.
    /// `None` when the job has no torrent state yet (its metadata is unknown).
    /// Invalid indices and an empty selection are errors.
    pub fn set_torrent_selection(
        &self,
        id: JobId,
        files: &[u32],
        first: Option<&[u32]>,
    ) -> Result<Option<ndm_types::torrent::TorrentJobState>, StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let json: Option<String> = tx
            .query_row(
                "SELECT state_json FROM torrent_jobs WHERE job_id = ?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(json) = json else { return Ok(None) };
        let mut state: ndm_types::torrent::TorrentJobState = serde_json::from_str(&json)?;
        if files.is_empty() {
            return Err(
                ndm_types::TypesError::InvalidValue("select at least one file".into()).into(),
            );
        }
        state.info.select(files)?;
        if let Some(first) = first {
            state.info.set_first(first)?;
        }
        tx.execute(
            "UPDATE torrent_jobs SET state_json = ?2 WHERE job_id = ?1",
            params![id.to_string(), serde_json::to_string(&state)?],
        )?;
        tx.commit()?;
        Ok(Some(state))
    }

    /// Queue a finished torrent job again, for files added to its selection. The receipt
    /// stays: it says which files were complete before. False if the job is not `Done`.
    pub fn reopen_torrent(&self, id: JobId) -> Result<bool, StoreError> {
        self.move_torrent(id, &JobState::Queued, "done", "reopened")
    }

    /// Undo [`Store::reopen_torrent`]: the job is finished as its receipt says.
    pub fn close_reopened(&self, id: JobId) -> Result<bool, StoreError> {
        self.move_torrent(id, &JobState::Done, "cancelled", "closed")
    }

    /// The two moves the state machine has no other use for.
    fn move_torrent(
        &self,
        id: JobId,
        to: &JobState,
        from: &str,
        event: &str,
    ) -> Result<bool, StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let n = tx.execute(
            "UPDATE jobs SET state = ?2, state_json = ?3, updated_at_ms = ?4
             WHERE id = ?1 AND state = ?5
               AND EXISTS (SELECT 1 FROM receipts WHERE job_id = ?1)
               AND EXISTS (SELECT 1 FROM torrent_jobs WHERE job_id = ?1)",
            params![
                id.to_string(),
                to.tag(),
                serde_json::to_string(to)?,
                now_ms(),
                from
            ],
        )?;
        if n > 0 {
            log_event(&tx, Some(id), event, "")?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    /// Record the verified bytes per file of a torrent job (the selection is untouched).
    pub fn set_torrent_progress(&self, id: JobId, file_done: &[u64]) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let json: Option<String> = tx
            .query_row(
                "SELECT state_json FROM torrent_jobs WHERE job_id = ?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(json) = json else { return Ok(()) };
        let mut state: ndm_types::torrent::TorrentJobState = serde_json::from_str(&json)?;
        state.file_done = file_done.to_vec();
        tx.execute(
            "UPDATE torrent_jobs SET state_json = ?2 WHERE job_id = ?1",
            params![id.to_string(), serde_json::to_string(&state)?],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The saved torrent state of a job, if it has any.
    pub fn get_torrent_state(
        &self,
        id: JobId,
    ) -> Result<Option<ndm_types::torrent::TorrentJobState>, StoreError> {
        let conn = self.lock()?;
        let json: Option<String> = conn
            .query_row(
                "SELECT state_json FROM torrent_jobs WHERE job_id = ?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    /// The saved `.torrent` bytes of a job, if the metadata was resolved.
    pub fn get_torrent_metainfo(&self, id: JobId) -> Result<Option<Vec<u8>>, StoreError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                "SELECT metainfo FROM torrent_jobs WHERE job_id = ?1",
                [id.to_string()],
                |r| r.get::<_, Option<Vec<u8>>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Append an audit event.
    pub fn log(&self, id: Option<JobId>, kind: &str, detail: &str) -> Result<(), StoreError> {
        let conn = self.lock()?;
        log_event(&conn, id, kind, detail)
    }

    /// Events for a job, oldest first.
    pub fn events_for(&self, id: JobId) -> Result<Vec<EventRecord>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, job_id, ts_ms, kind, detail FROM events WHERE job_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([id.to_string()], |r| {
            Ok(EventRecord {
                id: r.get(0)?,
                job_id: r.get(1)?,
                ts_ms: r.get(2)?,
                kind: r.get(3)?,
                detail: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Read a setting.
    pub fn get_setting(&self, key: &str) -> Result<Option<String>, StoreError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    /// Write a setting.
    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Forget a setting (nothing happens when there is none).
    pub fn delete_setting(&self, key: &str) -> Result<(), StoreError> {
        self.lock()?
            .execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }
}

/// What other devices did (`mesh`) is JSON that the device log reads: only its details go.
const BLANK_EVENTS_OF_JOB: &str = "UPDATE events SET detail =
    CASE WHEN kind = 'mesh' AND json_valid(detail) THEN json_set(detail, '$.detail', '') ELSE '' END
    WHERE job_id = ?1";

const JOB_SELECT: &str = "SELECT id, request_key, request_json, state_json, resolved_json,
                                 created_at_ms, updated_at_ms FROM jobs";

struct RawJob {
    id: String,
    key: String,
    request: String,
    state: String,
    resolved: Option<String>,
    created: i64,
    updated: i64,
}

impl RawJob {
    fn into_record(self) -> Result<JobRecord, StoreError> {
        Ok(JobRecord {
            id: self.id.parse()?,
            key: RequestKey::from_stored(self.key),
            request: serde_json::from_str(&self.request)?,
            state: serde_json::from_str(&self.state)?,
            resolved: self
                .resolved
                .map(|r| serde_json::from_str(&r))
                .transpose()?,
            created_at_ms: self.created,
            updated_at_ms: self.updated,
        })
    }
}

fn read_job_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawJob> {
    Ok(RawJob {
        id: r.get(0)?,
        key: r.get(1)?,
        request: r.get(2)?,
        state: r.get(3)?,
        resolved: r.get(4)?,
        created: r.get(5)?,
        updated: r.get(6)?,
    })
}

fn get_job_on(conn: &Connection, id: JobId) -> Result<JobRecord, StoreError> {
    conn.query_row(
        &format!("{JOB_SELECT} WHERE id = ?1"),
        [id.to_string()],
        read_job_row,
    )
    .optional()?
    .ok_or(StoreError::NotFound(id))?
    .into_record()
}

/// Bytes from 0 that are contiguously done.
fn contiguous_prefix(segs: &[SegmentRecord]) -> u64 {
    let mut sorted: Vec<_> = segs.to_vec();
    sorted.sort_by_key(|s| s.start);
    let mut pos = 0;
    for s in sorted {
        if s.start != pos {
            break;
        }
        pos = s.start + s.done;
        if s.done < s.end - s.start {
            break;
        }
    }
    pos
}

fn insert_segment(tx: &Transaction<'_>, id: JobId, s: &SegmentRecord) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO segments (job_id, start, \"end\", done) VALUES (?1, ?2, ?3, ?4)",
        params![
            id.to_string(),
            to_i64(s.start),
            to_i64(s.end),
            to_i64(s.done)
        ],
    )?;
    Ok(())
}

pub(crate) fn log_event(
    conn: &Connection,
    id: Option<JobId>,
    kind: &str,
    detail: &str,
) -> Result<(), StoreError> {
    conn.execute(
        "INSERT INTO events (job_id, ts_ms, kind, detail) VALUES (?1, ?2, ?3, ?4)",
        params![id.map(|i| i.to_string()), now_ms(), kind, detail],
    )?;
    Ok(())
}

/// Another connection is writing just now.
fn must_wait(e: &StoreError) -> bool {
    match e {
        StoreError::Sqlite(e)
        | StoreError::Migration(rusqlite_migration::Error::RusqliteError { err: e, .. }) => {
            is_busy(e)
        }
        _ => false,
    }
}

/// Bring the tables up to date. Another process may do the same just now (two starting for
/// the first time): then a step fails here because it was done there. Go on from where that
/// one got to; without progress the error is real.
fn migrate(conn: &mut Connection) -> Result<(), StoreError> {
    let version = |c: &Connection| c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0));
    let mut before = version(conn)?;
    while let Err(e) = migrations().to_latest(conn) {
        let now = version(conn)?;
        if now <= before {
            return Err(e.into());
        }
        before = now;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_may_open_a_new_database_at_once() {
        for _ in 0..20 {
            let tmp = tempfile::tempdir().expect("tmp");
            let db = tmp.path().join("ndm.db");
            let gate = std::sync::Barrier::new(6);
            std::thread::scope(|s| {
                let all: Vec<_> = (0..6)
                    .map(|_| {
                        s.spawn(|| {
                            gate.wait();
                            Store::open(&db).map(|_| ())
                        })
                    })
                    .collect();
                for t in all {
                    t.join().expect("thread").expect("open");
                }
            });
        }
    }
    use ndm_types::{ErrorClass, JobError};

    fn req(url: &str) -> JobRequest {
        JobRequest::http_to_dir(url, "/tmp/dl").expect("request")
    }

    #[cfg(unix)]
    #[test]
    fn the_database_is_for_this_user_alone() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().expect("tmp");
        let mode = |p: &Path| std::fs::metadata(p).expect("there").permissions().mode() & 0o777;
        let set = |p: &Path, m| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).expect("mode");
        };
        // A new folder.
        let db = tmp.path().join("new/data/ndm.db");
        let store = Store::open(&db).expect("open");
        assert_eq!(mode(db.parent().expect("dir")), 0o700);
        assert_eq!(mode(&db), 0o600);
        assert_eq!(mode(&tmp.path().join("new/data/ndm.db-wal")), 0o600);
        drop(store);
        // One that is there may be shared; what was left open in it is closed.
        let shared = tmp.path().join("shared");
        std::fs::create_dir(&shared).expect("dir");
        set(&shared, 0o755);
        for name in ["ndm.db", "ndm.db-wal"] {
            std::fs::write(shared.join(name), "").expect("file");
            set(&shared.join(name), 0o644);
        }
        let _store = Store::open(&shared.join("ndm.db")).expect("open");
        assert_eq!(mode(&shared), 0o755);
        assert_eq!(mode(&shared.join("ndm.db")), 0o600);
        assert_eq!(mode(&shared.join("ndm.db-wal")), 0o600);
    }

    #[test]
    fn delete_removes_the_job_and_its_children() {
        let store = Store::open_in_memory().expect("store");
        let job = store.insert_job(&req("http://e/a")).expect("insert");
        store
            .replace_segments(
                job.id,
                &[SegmentRecord {
                    start: 0,
                    end: 10,
                    done: 0,
                }],
            )
            .expect("segments");
        store.finish_job(&receipt(job.id)).expect("finish");
        store.delete_job(job.id).expect("delete");
        assert!(matches!(
            store.get_job(job.id),
            Err(StoreError::NotFound(_))
        ));
        assert!(store.get_receipt(job.id).expect("receipt").is_none());
        assert!(matches!(
            store.delete_job(job.id),
            Err(StoreError::NotFound(_))
        ));
    }

    /// Every file the store has written, as one lump of bytes.
    fn on_disk(dir: &Path) -> Vec<u8> {
        std::fs::read_dir(dir)
            .expect("dir")
            .flat_map(|f| std::fs::read(f.expect("file").path()).expect("read"))
            .collect()
    }

    fn holds(dir: &Path, word: &str) -> bool {
        on_disk(dir)
            .windows(word.len())
            .any(|w| w == word.as_bytes())
    }

    #[test]
    fn a_deleted_download_leaves_no_link_on_the_disk() {
        let dir = tempfile::tempdir().expect("dir");
        let s = Store::open(&dir.path().join("jobs.db")).expect("open");
        let word = "very-secret-link";
        let mut r = req(&format!("http://very-secret-link.example/{word}"));
        r.headers = vec![("Referer".into(), format!("http://{word}/"))];
        let job = s.insert_job(&r).expect("insert");
        let kept = s.insert_job(&req("http://e/kept-link")).expect("insert");
        let key = ndm_types::source_key(&r.source);
        for key in [key.clone(), format!("{key}:3")] {
            s.put_blob(
                &crate::BlobRecord {
                    digest: "d".into(),
                    sha256: None,
                    size: 1,
                    path: "/cache/d".into(),
                    in_place: false,
                    mtime_ms: None,
                    refcount: 0,
                    last_used_ms: 0,
                },
                Some(&crate::SourceRecord {
                    source_key: key,
                    blob_digest: Some("d".into()),
                    etag: None,
                    last_modified: None,
                    size: None,
                    final_url: Some(format!("http://{word}/final")),
                    filename: Some(format!("{word}.bin")),
                    updated_at_ms: 0,
                }),
            )
            .expect("blob");
        }
        s.log(Some(job.id), "restart", word).expect("log");
        let mesh = format!(r#"{{"device":"tv","action":"add","detail":"{word}"}}"#);
        s.log_mesh(Some(job.id), &mesh).expect("log");
        s.log_mesh(Some(kept.id), r#"{"device":"tv","detail":"kept"}"#)
            .expect("log");
        assert!(holds(dir.path(), word));

        s.delete_job(job.id).expect("delete");

        // While the store is open, as it is for as long as NDM runs.
        assert!(!holds(dir.path(), word));
        assert!(s.get_source(&key).expect("source").is_none());
        assert!(holds(dir.path(), "kept-link"));
        let log = s.mesh_log(10).expect("log");
        assert_eq!(log[0].detail, r#"{"device":"tv","detail":"kept"}"#);
        assert_eq!(
            log[1].detail,
            r#"{"device":"tv","action":"add","detail":""}"#
        );
    }

    #[test]
    fn a_reader_does_not_hold_up_a_delete_and_the_next_sweep_finishes_it() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("jobs.db");
        let s = Store::open(&path).expect("open");
        let job = s
            .insert_job(&req("http://e/very-secret-link"))
            .expect("insert");
        let other = Connection::open(&path).expect("open");
        other
            .execute_batch("BEGIN; SELECT count(*) FROM jobs;")
            .expect("read");
        let begun = std::time::Instant::now();
        s.delete_job(job.id).expect("delete");
        assert!(begun.elapsed() < std::time::Duration::from_secs(3));
        other.execute_batch("COMMIT").expect("done");
        s.sweep().expect("sweep");
        assert!(!holds(dir.path(), "very-secret-link"));
    }

    #[test]
    fn a_finished_download_forgets_its_login_and_its_page() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("jobs.db");
        let s = Store::open(&path).expect("open");
        let mut r = req("http://e/x");
        r.cookies.push("sid=very-secret-cookie");
        r.headers = vec![
            ("Authorization".into(), "Bearer very-secret-token".into()),
            ("Referer".into(), "http://very-secret-page/".into()),
            ("Accept".into(), "*/*".into()),
        ];
        let job = s.insert_job(&r).expect("insert");
        s.set_state(job.id, &JobState::Resolving).expect("state");
        s.set_state(job.id, &JobState::Transferring).expect("state");
        // Needed to go on after a pause.
        assert_eq!(s.get_job(job.id).expect("get").request.cookies.len(), 1);
        s.finish_job(&receipt(job.id)).expect("finish");
        let left = s.get_job(job.id).expect("get").request;
        assert!(left.cookies.is_empty());
        assert_eq!(left.headers, [("Accept".into(), "*/*".into())]);
        drop(s);
        for f in std::fs::read_dir(dir.path()).expect("list") {
            let bytes = std::fs::read(f.expect("entry").path()).expect("read");
            let has = |w: &[u8]| bytes.windows(w.len()).any(|x| x == w);
            assert!(!has(b"very-secret"), "still in the file");
        }
    }

    fn receipt(id: JobId) -> Receipt {
        Receipt {
            job_id: id,
            source_url: "http://e/x".into(),
            final_url: "http://e/x".into(),
            path: "/tmp/dl/x".into(),
            size: 3,
            sha256: "00".repeat(32),
            blake3: "11".repeat(32),
            verified: None,
            etag: None,
            last_modified: None,
            started_at_ms: 1,
            finished_at_ms: 2,
            bytes_downloaded: 3,
            restarts: 0,
            from_cache: false,
            torrent: None,
            publisher: None,
        }
    }

    #[test]
    fn insert_get_roundtrip() {
        let s = Store::open_in_memory().expect("store");
        let job = s.insert_job(&req("http://e/x")).expect("insert");
        let back = s.get_job(job.id).expect("get");
        assert_eq!(back.state, JobState::Queued);
        assert_eq!(back.request, job.request);
        assert_eq!(back.key, job.key);
        assert_eq!(s.list_jobs().expect("list").len(), 1);
    }

    #[test]
    fn latest_job_for_key_returns_newest() {
        let s = Store::open_in_memory().expect("store");
        let r = req("http://e/x");
        let a = s.insert_job(&r).expect("a");
        let b = s.insert_job(&r).expect("b");
        let latest = s.latest_job_for_key(&b.key).expect("q").expect("some");
        assert_eq!(latest.id, b.id);
        assert_ne!(a.id, b.id);
        assert!(
            s.latest_job_for_key(&RequestKey::from_stored("nope".into()))
                .expect("q")
                .is_none()
        );
    }

    #[test]
    fn state_transitions_are_enforced_and_logged() {
        let s = Store::open_in_memory().expect("store");
        let job = s.insert_job(&req("http://e/x")).expect("insert");
        s.set_state(job.id, &JobState::Resolving).expect("t1");
        s.set_state(job.id, &JobState::Transferring).expect("t2");
        let fail = JobState::Failed(JobError::new(ErrorClass::Permanent, "404"));
        s.set_state(job.id, &fail).expect("fail");
        // Failed -> Transferring is not allowed, Failed -> Queued is.
        assert!(matches!(
            s.set_state(job.id, &JobState::Transferring),
            Err(StoreError::InvalidTransition { .. })
        ));
        assert_eq!(s.get_job(job.id).expect("get").state, fail);
        s.set_state(job.id, &JobState::Queued).expect("retry");
        assert_eq!(s.events_for(job.id).expect("events").len(), 5);
    }

    #[test]
    fn segments_roundtrip_and_checkpoint_replace() {
        let s = Store::open_in_memory().expect("store");
        let job = s.insert_job(&req("http://e/x")).expect("insert");
        let segs = [
            SegmentRecord {
                start: 0,
                end: 50,
                done: 10,
            },
            SegmentRecord {
                start: 50,
                end: 100,
                done: 0,
            },
        ];
        s.replace_segments(job.id, &segs).expect("replace");
        assert_eq!(s.load_segments(job.id).expect("load"), segs);
        let after = [
            SegmentRecord {
                start: 0,
                end: 25,
                done: 25,
            },
            SegmentRecord {
                start: 25,
                end: 50,
                done: 0,
            },
            SegmentRecord {
                start: 50,
                end: 100,
                done: 40,
            },
        ];
        s.checkpoint_segments(job.id, &after).expect("checkpoint");
        assert_eq!(s.load_segments(job.id).expect("load"), after);
    }

    #[test]
    fn hash_checkpoint_is_bounded_by_the_frontier_and_cleared_on_restart() {
        let s = Store::open_in_memory().expect("store");
        let job = s.insert_job(&req("http://e/x")).expect("insert");
        let segs = [
            SegmentRecord {
                start: 0,
                end: 100,
                done: 100,
            },
            SegmentRecord {
                start: 100,
                end: 200,
                done: 30,
            },
            SegmentRecord {
                start: 200,
                end: 300,
                done: 100,
            },
        ];
        // Frontier is 130: a state at 120 is stored, one at 140 is not.
        s.checkpoint_with_hash(job.id, &segs, Some((120, b"state-120")))
            .expect("ckpt");
        assert_eq!(
            s.load_hash_checkpoint(job.id).expect("load"),
            Some((120, b"state-120".to_vec()))
        );
        s.checkpoint_with_hash(job.id, &segs, Some((140, b"too-far")))
            .expect("ckpt");
        assert_eq!(
            s.load_hash_checkpoint(job.id)
                .expect("load")
                .expect("some")
                .0,
            120
        );
        // An older state never replaces a newer one.
        s.checkpoint_with_hash(job.id, &segs, Some((100, b"older")))
            .expect("ckpt");
        assert_eq!(
            s.load_hash_checkpoint(job.id)
                .expect("load")
                .expect("some")
                .0,
            120
        );
        // A fresh resolution (restart from zero) drops it together with the segments.
        s.save_fresh_resolution(
            job.id,
            &Resolved {
                final_url: "http://e/x".into(),
                size: Some(300),
                accepts_ranges: true,
                content_type: None,
                etag: None,
                last_modified: None,
                filename: "x".into(),
                part_path: "/tmp/x.part".into(),
                restarts: 0,
                target: None,
                together: None,
            },
        )
        .expect("fresh");
        assert_eq!(s.load_hash_checkpoint(job.id).expect("load"), None);
    }

    #[test]
    fn bad_segment_rolls_back_whole_checkpoint() {
        let s = Store::open_in_memory().expect("store");
        let job = s.insert_job(&req("http://e/x")).expect("insert");
        let good = [SegmentRecord {
            start: 0,
            end: 10,
            done: 1,
        }];
        s.replace_segments(job.id, &good).expect("replace");
        // done > length violates the CHECK constraint -> whole tx rolls back.
        let bad = [
            SegmentRecord {
                start: 0,
                end: 5,
                done: 2,
            },
            SegmentRecord {
                start: 5,
                end: 10,
                done: 99,
            },
        ];
        assert!(s.checkpoint_segments(job.id, &bad).is_err());
        assert_eq!(s.load_segments(job.id).expect("load"), good);
    }

    #[test]
    fn finish_job_is_atomic_and_final() {
        let s = Store::open_in_memory().expect("store");
        let job = s.insert_job(&req("http://e/x")).expect("insert");
        s.replace_segments(
            job.id,
            &[SegmentRecord {
                start: 0,
                end: 3,
                done: 3,
            }],
        )
        .expect("segs");
        s.finish_job(&receipt(job.id)).expect("finish");
        assert_eq!(s.get_job(job.id).expect("get").state, JobState::Done);
        assert!(s.load_segments(job.id).expect("segs").is_empty());
        assert_eq!(s.get_receipt(job.id).expect("r"), Some(receipt(job.id)));
        assert!(s.set_state(job.id, &JobState::Queued).is_err());
        assert!(s.finish_job(&receipt(job.id)).is_err());
    }

    #[test]
    fn resumable_jobs_cover_queued_paused_and_in_flight() {
        let s = Store::open_in_memory().expect("store");
        let ids: Vec<_> = (0..5)
            .map(|i| {
                s.insert_job(&req(&format!("http://e/{i}")))
                    .expect("insert")
                    .id
            })
            .collect();
        s.set_state(ids[1], &JobState::Transferring).expect("t");
        s.set_state(ids[2], &JobState::Paused).expect("p");
        s.set_state(ids[3], &JobState::Done).expect("d");
        s.set_state(ids[4], &JobState::Cancelled).expect("c");
        let mut got: Vec<_> = s
            .resumable_jobs()
            .expect("r")
            .into_iter()
            .map(|j| j.id)
            .collect();
        got.sort_by_key(ToString::to_string);
        let mut want = vec![ids[0], ids[1], ids[2]];
        want.sort_by_key(ToString::to_string);
        assert_eq!(got, want);
    }

    #[test]
    fn resolved_and_settings_persist_across_reopen() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("sub").join("ndm.db");
        let id;
        {
            let s = Store::open(&path).expect("open");
            let job = s.insert_job(&req("http://e/x")).expect("insert");
            id = job.id;
            s.replace_segments(
                id,
                &[SegmentRecord {
                    start: 0,
                    end: 9,
                    done: 3,
                }],
            )
            .expect("segments");
            s.save_fresh_resolution(
                id,
                &Resolved {
                    final_url: "http://e/y".into(),
                    size: Some(9),
                    accepts_ranges: true,
                    content_type: None,
                    etag: Some("\"a\"".into()),
                    last_modified: None,
                    filename: "y.bin".into(),
                    part_path: "/tmp/dl/y.bin.part".into(),
                    restarts: 0,
                    target: None,
                    together: None,
                },
            )
            .expect("resolved");
            // A fresh resolution clears the segments atomically.
            assert!(s.load_segments(id).expect("segments").is_empty());
            s.set_setting("k", "v").expect("setting");
        }
        let s = Store::open(&path).expect("reopen");
        let job = s.get_job(id).expect("get");
        assert_eq!(job.resolved.expect("resolved").filename, "y.bin");
        assert_eq!(s.get_setting("k").expect("get"), Some("v".into()));
        assert_eq!(s.get_setting("missing").expect("get"), None);
        // WAL mode is on for file DBs.
        let conn = Connection::open(&path).expect("raw");
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .expect("mode");
        assert_eq!(mode, "wal");
    }

    #[test]
    fn only_one_store_can_drive_a_database() {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("ndm.db");
        let a = Store::open(&path).expect("a");
        let b = Store::open(&path).expect("b opens fine for reading");
        a.acquire_driver_lock().expect("a drives");
        a.clone()
            .acquire_driver_lock()
            .expect("clones share the lock");
        assert!(matches!(
            b.acquire_driver_lock(),
            Err(StoreError::Locked(_))
        ));
        // Reads and listing still work for the second handle.
        assert!(b.list_jobs().expect("list").is_empty());
        drop(a);
        b.acquire_driver_lock()
            .expect("released with the last handle");
    }

    #[test]
    fn unknown_job_is_not_found() {
        let s = Store::open_in_memory().expect("store");
        assert!(matches!(
            s.get_job(JobId::new()),
            Err(StoreError::NotFound(_))
        ));
    }
}
