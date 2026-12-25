//! Automation persistence (M1 item 6): per-job schedule and conditions,
//! download windows, watch folders and the ledger of processed files.

use std::collections::HashMap;

use ndm_types::JobId;
use ndm_types::automation::{
    ConditionDefaults, JobAutomation, NewWatchFolder, NewWindow, TimeWindow, WatchFolder, WindowDef,
};
use rusqlite::{OptionalExtension, params};

use crate::error::StoreError;
use crate::store::{Store, now_ms, to_i64, to_u64};

/// Migration: the automation tables.
pub(crate) const MIGRATION: &str = r#"
-- What keeps a job from starting yet (`JobAutomation` as JSON). `overridden`
-- is set when the person pressed Resume / "Start now": the gate lets the job through.
CREATE TABLE job_automation (
    job_id     TEXT PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    auto_json  TEXT NOT NULL,
    overridden INTEGER NOT NULL DEFAULT 0
);

-- Download windows (`TimeWindow` as JSON) and the speed cap that applies while one is open.
CREATE TABLE automation_windows (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    window_json TEXT NOT NULL,
    cap_bps     INTEGER
);

CREATE TABLE watch_folders (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    path     TEXT NOT NULL UNIQUE,
    dest     TEXT,
    done_dir TEXT
);

-- Files a watch folder has processed, by content hash: the same content is never started twice.
CREATE TABLE watch_ledger (
    sha256          TEXT PRIMARY KEY,
    file            TEXT NOT NULL,
    outcome         TEXT NOT NULL,
    processed_at_ms INTEGER NOT NULL
);
"#;

const DEFAULTS_KEY: &str = "automation_defaults";

impl Store {
    /// Save a job's automation (replacing any), clearing the override.
    pub fn set_job_automation(&self, id: JobId, auto: &JobAutomation) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO job_automation (job_id, auto_json, overridden) VALUES (?1, ?2, 0)
             ON CONFLICT(job_id) DO UPDATE SET auto_json = excluded.auto_json, overridden = 0",
            params![id.to_string(), serde_json::to_string(auto)?],
        )?;
        Ok(())
    }

    /// Remove a job's automation (it then never waits).
    pub fn clear_job_automation(&self, id: JobId) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM job_automation WHERE job_id = ?1",
            [id.to_string()],
        )?;
        Ok(())
    }

    /// Let the job through the gate (or stop doing so). Does nothing for a job without automation.
    pub fn set_job_override(&self, id: JobId, overridden: bool) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE job_automation SET overridden = ?2 WHERE job_id = ?1",
            params![id.to_string(), overridden],
        )?;
        Ok(())
    }

    /// One job's automation and whether it is overridden.
    pub fn get_job_automation(
        &self,
        id: JobId,
    ) -> Result<Option<(JobAutomation, bool)>, StoreError> {
        let conn = self.lock()?;
        let row: Option<(String, bool)> = conn
            .query_row(
                "SELECT auto_json, overridden FROM job_automation WHERE job_id = ?1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(json, o)| Ok((serde_json::from_str(&json)?, o)))
            .transpose()
    }

    /// Every job's automation (for the dispatcher).
    pub fn all_job_automation(&self) -> Result<HashMap<JobId, (JobAutomation, bool)>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT job_id, auto_json, overridden FROM job_automation")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, bool>(2)?,
            ))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (id, json, o) = row?;
            let (Ok(id), Ok(auto)) = (id.parse::<JobId>(), serde_json::from_str(&json)) else {
                continue;
            };
            out.insert(id, (auto, o));
        }
        Ok(out)
    }

    /// The conditions new jobs get by default.
    pub fn condition_defaults(&self) -> Result<ConditionDefaults, StoreError> {
        Ok(match self.get_setting(DEFAULTS_KEY)? {
            Some(json) => serde_json::from_str(&json).unwrap_or_default(),
            None => ConditionDefaults::default(),
        })
    }

    /// Replace the default conditions.
    pub fn set_condition_defaults(&self, d: &ConditionDefaults) -> Result<(), StoreError> {
        self.set_setting(DEFAULTS_KEY, &serde_json::to_string(d)?)
    }

    /// Add a download window.
    pub fn add_window(&self, w: &NewWindow) -> Result<WindowDef, StoreError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO automation_windows (window_json, cap_bps) VALUES (?1, ?2)",
            params![serde_json::to_string(&w.window)?, w.cap_bps.map(to_i64)],
        )?;
        Ok(WindowDef {
            id: conn.last_insert_rowid(),
            window: w.window,
            cap_bps: w.cap_bps,
        })
    }

    /// All download windows, oldest first.
    pub fn list_windows(&self) -> Result<Vec<WindowDef>, StoreError> {
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare("SELECT id, window_json, cap_bps FROM automation_windows ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, json, cap) = row?;
            let window: TimeWindow = serde_json::from_str(&json)?;
            out.push(WindowDef {
                id,
                window,
                cap_bps: cap.map(to_u64),
            });
        }
        Ok(out)
    }

    /// Remove a window; false if there was none with that id.
    pub fn delete_window(&self, id: i64) -> Result<bool, StoreError> {
        let conn = self.lock()?;
        Ok(conn.execute("DELETE FROM automation_windows WHERE id = ?1", [id])? > 0)
    }

    /// Add a watch folder. `Ok(None)` if the folder is already watched.
    pub fn add_watch_folder(&self, w: &NewWatchFolder) -> Result<Option<WatchFolder>, StoreError> {
        let conn = self.lock()?;
        let n = conn.execute(
            "INSERT OR IGNORE INTO watch_folders (path, dest, done_dir) VALUES (?1, ?2, ?3)",
            params![w.path, w.dest, w.done_dir],
        )?;
        if n == 0 {
            return Ok(None);
        }
        Ok(Some(WatchFolder {
            id: conn.last_insert_rowid(),
            path: w.path.clone(),
            dest: w.dest.clone(),
            done_dir: w.done_dir.clone(),
        }))
    }

    /// All watch folders, oldest first.
    pub fn list_watch_folders(&self) -> Result<Vec<WatchFolder>, StoreError> {
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare("SELECT id, path, dest, done_dir FROM watch_folders ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok(WatchFolder {
                id: r.get(0)?,
                path: r.get(1)?,
                dest: r.get(2)?,
                done_dir: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Stop watching a folder; false if there was none with that id.
    pub fn delete_watch_folder(&self, id: i64) -> Result<bool, StoreError> {
        let conn = self.lock()?;
        Ok(conn.execute("DELETE FROM watch_folders WHERE id = ?1", [id])? > 0)
    }

    /// Has a watch folder processed a file with this content hash before?
    pub fn ledger_seen(&self, sha256: &str) -> Result<bool, StoreError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                "SELECT 1 FROM watch_ledger WHERE sha256 = ?1",
                [sha256],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Remember a processed file.
    pub fn ledger_record(&self, sha256: &str, file: &str, outcome: &str) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT OR IGNORE INTO watch_ledger (sha256, file, outcome, processed_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![sha256, file, outcome, now_ms()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use ndm_types::JobRequest;
    use ndm_types::automation::{JobWindow, Weekdays};

    fn win() -> TimeWindow {
        TimeWindow {
            days: Weekdays::WEEKDAYS,
            start_min: 60,
            end_min: 420,
        }
    }

    #[test]
    fn job_automation_round_trips_and_goes_with_the_job() {
        let store = Store::open_in_memory().unwrap();
        let job = store
            .insert_job(&JobRequest::http_to_dir("http://example.com/a", "/tmp").unwrap())
            .unwrap();
        assert!(store.get_job_automation(job.id).unwrap().is_none());
        let auto = JobAutomation {
            start_at_ms: Some(5),
            window: JobWindow::Custom(win()),
            unmetered: true,
            on_power: false,
        };
        store.set_job_automation(job.id, &auto).unwrap();
        assert_eq!(
            store.get_job_automation(job.id).unwrap(),
            Some((auto, false))
        );
        store.set_job_override(job.id, true).unwrap();
        assert_eq!(store.all_job_automation().unwrap()[&job.id], (auto, true));
        // Changing the automation clears the override.
        store.set_job_automation(job.id, &auto).unwrap();
        assert!(!store.get_job_automation(job.id).unwrap().unwrap().1);
        store.delete_job(job.id).unwrap();
        assert!(store.all_job_automation().unwrap().is_empty());
    }

    #[test]
    fn windows_folders_defaults_and_ledger_persist() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ndm.db");
        {
            let store = Store::open(&path).unwrap();
            let w = store
                .add_window(&NewWindow {
                    window: win(),
                    cap_bps: Some(1_000_000),
                })
                .unwrap();
            assert_eq!(store.list_windows().unwrap(), vec![w]);
            store
                .add_watch_folder(&NewWatchFolder {
                    path: "/w".into(),
                    dest: Some("/d".into()),
                    done_dir: None,
                })
                .unwrap()
                .unwrap();
            assert!(
                store
                    .add_watch_folder(&NewWatchFolder {
                        path: "/w".into(),
                        dest: None,
                        done_dir: None,
                    })
                    .unwrap()
                    .is_none(),
                "the same folder twice"
            );
            store
                .set_condition_defaults(&ConditionDefaults {
                    unmetered: true,
                    on_power: false,
                })
                .unwrap();
            assert!(!store.ledger_seen("abc").unwrap());
            store
                .ledger_record("abc", "/w/x.txt", "1 download")
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.list_windows().unwrap().len(), 1);
        assert_eq!(store.list_windows().unwrap()[0].cap_bps, Some(1_000_000));
        assert_eq!(
            store.list_watch_folders().unwrap()[0].dest.as_deref(),
            Some("/d")
        );
        assert!(store.condition_defaults().unwrap().unmetered);
        assert!(store.ledger_seen("abc").unwrap());
        let id = store.list_windows().unwrap()[0].id;
        assert!(store.delete_window(id).unwrap());
        assert!(!store.delete_window(id).unwrap());
        let id = store.list_watch_folders().unwrap()[0].id;
        assert!(store.delete_watch_folder(id).unwrap());
        assert!(store.list_watch_folders().unwrap().is_empty());
    }
}
