//! NDM Mesh persistence: the signed membership log, where devices were last reached, and
//! which agent started which download on which device. What the entries mean is `ndm-mesh`'s
//! business; here they are opaque text.

use std::collections::HashMap;

use ndm_types::JobId;
use rusqlite::{OptionalExtension, params};

use crate::error::StoreError;
use crate::store::{EventRecord, Store, now_ms};

/// Migration: the mesh tables.
pub(crate) const MIGRATION: &str = r#"
-- Signed membership entries in the order they were accepted (parents before children).
CREATE TABLE group_log (
    seq   INTEGER PRIMARY KEY AUTOINCREMENT,
    hash  TEXT NOT NULL UNIQUE,
    entry TEXT NOT NULL
);

-- Where a device was last reached (JSON list of ip:port).
CREATE TABLE mesh_peers (
    device       TEXT PRIMARY KEY,
    addrs_json   TEXT NOT NULL,
    last_seen_ms INTEGER
);

-- Downloads that agents of this device asked for on other devices.
CREATE TABLE mesh_jobs (
    client  TEXT NOT NULL,
    device  TEXT NOT NULL,
    job_id  TEXT NOT NULL,
    started INTEGER NOT NULL,
    PRIMARY KEY (client, device, job_id)
);
"#;

/// `events.kind` of what other devices did here.
const EVENT_KIND: &str = "mesh";
/// Lines of the devices' audit log that are kept.
const MESH_LOG_KEPT: u32 = if cfg!(test) { 20 } else { 5000 };

/// Where a device was last reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRecord {
    /// `ip:port` addresses, most recent first.
    pub addrs: Vec<String>,
    /// Unix ms; unset if only others have reached it.
    pub last_seen_ms: Option<i64>,
}

impl Store {
    /// Append membership entries `(hash, entry)`, all or none. Known hashes are skipped.
    pub fn append_group_log(&self, entries: &[(String, String)]) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        for (hash, entry) in entries {
            tx.execute(
                "INSERT OR IGNORE INTO group_log (hash, entry) VALUES (?1, ?2)",
                params![hash, entry],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The membership entries, in the order they were appended.
    pub fn group_log(&self) -> Result<Vec<String>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT entry FROM group_log ORDER BY seq")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Forget the group: membership, addresses and what was started elsewhere.
    pub fn clear_group(&self) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        for table in ["group_log", "mesh_peers", "mesh_jobs"] {
            tx.execute(&format!("DELETE FROM {table}"), [])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Replace the addresses of `device`; `seen`: it was reached just now.
    pub fn put_mesh_peer(
        &self,
        device: &str,
        addrs: &[String],
        seen: bool,
    ) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO mesh_peers (device, addrs_json, last_seen_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT(device) DO UPDATE SET addrs_json = excluded.addrs_json,
                 last_seen_ms = coalesce(excluded.last_seen_ms, last_seen_ms)",
            params![device, serde_json::to_string(addrs)?, seen.then(now_ms)],
        )?;
        Ok(())
    }

    /// Where the devices were last reached, by device id.
    pub fn mesh_peers(&self) -> Result<HashMap<String, PeerRecord>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT device, addrs_json, last_seen_ms FROM mesh_peers")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?))
        })?;
        rows.map(|r| {
            let (device, addrs, last_seen_ms) = r?;
            let addrs = serde_json::from_str(&addrs)?;
            Ok((
                device,
                PeerRecord {
                    addrs,
                    last_seen_ms,
                },
            ))
        })
        .collect()
    }

    /// Remember that `client` asked `device` for a job; `started`: its request created it.
    pub fn link_mesh_job(
        &self,
        client: &str,
        device: &str,
        job: JobId,
        started: bool,
    ) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT OR IGNORE INTO mesh_jobs (client, device, job_id, started)
             VALUES (?1, ?2, ?3, ?4)",
            params![client, device, job.to_string(), started],
        )?;
        Ok(())
    }

    /// `Some(started)` if `client` asked `device` for this job.
    pub fn mesh_job(
        &self,
        client: &str,
        device: &str,
        job: JobId,
    ) -> Result<Option<bool>, StoreError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                "SELECT started FROM mesh_jobs WHERE client = ?1 AND device = ?2 AND job_id = ?3",
                params![client, device, job.to_string()],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Write what another device did here to the audit log (`detail` is JSON). Only the
    /// latest [`MESH_LOG_KEPT`] are kept: others decide how many there are.
    pub fn log_mesh(&self, job: Option<JobId>, detail: &str) -> Result<(), StoreError> {
        self.log(job, EVENT_KIND, detail)?;
        self.lock()?.execute(
            "DELETE FROM events WHERE kind = ?1 AND id <= (SELECT id FROM events
             WHERE kind = ?1 ORDER BY id DESC LIMIT 1 OFFSET ?2)",
            params![EVENT_KIND, MESH_LOG_KEPT],
        )?;
        Ok(())
    }

    /// The latest `limit` audit entries written by [`Store::log_mesh`], newest first.
    pub fn mesh_log(&self, limit: u32) -> Result<Vec<EventRecord>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, job_id, ts_ms, kind, detail FROM events
             WHERE kind = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![EVENT_KIND, limit], |r| {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_peers_and_jobs() {
        let s = Store::open_in_memory().expect("store");
        let e = |h: &str| (h.to_owned(), format!("entry {h}"));
        s.append_group_log(&[e("b"), e("a")]).expect("append");
        s.append_group_log(&[e("a"), e("c")]).expect("append");
        assert_eq!(
            s.group_log().expect("log"),
            ["entry b", "entry a", "entry c"]
        );

        let peer = |addr: &str, seen| {
            s.put_mesh_peer("d1", &[addr.into()], seen).expect("put");
            s.mesh_peers().expect("peers").remove("d1").expect("d1")
        };
        assert_eq!(peer("1.2.3.4:5", false).last_seen_ms, None);
        let seen = peer("1.2.3.4:5", true).last_seen_ms;
        assert!(seen.is_some());
        let now = peer("1.2.3.4:6", false);
        assert_eq!(
            (now.addrs, now.last_seen_ms),
            (vec!["1.2.3.4:6".into()], seen)
        );

        let job = JobId::new();
        s.link_mesh_job("bot", "d1", job, true).expect("link");
        s.link_mesh_job("bot", "d1", job, false).expect("link");
        assert_eq!(s.mesh_job("bot", "d1", job).expect("job"), Some(true));
        assert_eq!(s.mesh_job("bot", "d2", job).expect("job"), None);
        assert_eq!(s.mesh_job("other", "d1", job).expect("job"), None);

        s.log(None, "agent", "x").expect("log");
        s.log_mesh(Some(job), "{}").expect("log");
        let log = s.mesh_log(10).expect("log");
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].job_id, Some(job.to_string()));

        s.clear_group().expect("clear");
        assert!(s.group_log().expect("log").is_empty());
        assert!(s.mesh_peers().expect("peers").is_empty());
        assert_eq!(s.mesh_log(10).expect("log").len(), 1, "the audit log stays");
    }

    #[test]
    fn the_audit_log_of_devices_does_not_grow_without_end() {
        let s = Store::open_in_memory().expect("store");
        s.log(None, "agent", "stays").expect("log");
        for i in 0..MESH_LOG_KEPT + 5 {
            s.log_mesh(None, &i.to_string()).expect("log");
        }
        let log = s.mesh_log(u32::MAX).expect("log");
        assert_eq!(log.len(), MESH_LOG_KEPT as usize);
        assert_eq!(
            log.last().map(|e| e.detail.as_str()),
            Some("5"),
            "the latest stay"
        );
        let conn = s.lock().expect("lock");
        let all: u32 = conn
            .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
            .expect("count");
        assert_eq!(all, MESH_LOG_KEPT + 1, "others are left alone");
    }
}
