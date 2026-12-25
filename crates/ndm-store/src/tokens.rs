//! Local API client tokens (`client_tokens` table, migration 4).
//!
//! The store never sees a token itself, only its hash; hashing and token
//! generation live in the API crate.

use std::collections::HashSet;

use ndm_types::{AgentLimits, ClientScope, JobId, TypesError};
use rusqlite::{OptionalExtension, Row, params};

use crate::error::StoreError;
use crate::store::{Store, now_ms};

/// A registered API client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientToken {
    /// Random id (not secret; used to revoke).
    pub id: String,
    /// Human label, e.g. `desktop`, `cli`, `claude-code`.
    pub name: String,
    /// What kind of client this is.
    pub scope: ClientScope,
    /// Creation time (unix ms).
    pub created_at_ms: i64,
    /// Last request seen with this token (unix ms; updated at most once a minute).
    pub last_used_ms: Option<i64>,
    /// Set when revoked; a revoked token never authenticates again.
    pub revoked_at_ms: Option<i64>,
    /// What an agent may do (no limits for other scopes).
    pub limits: AgentLimits,
}

const COLS: &str = "id, name, scope, created_at_ms, last_used_ms, revoked_at_ms, limits_json";

type Raw = (ClientToken, String, Option<String>);

fn read(row: &Row<'_>) -> rusqlite::Result<Raw> {
    let scope: String = row.get(2)?;
    Ok((
        ClientToken {
            id: row.get(0)?,
            name: row.get(1)?,
            scope: ClientScope::Cli,
            created_at_ms: row.get(3)?,
            last_used_ms: row.get(4)?,
            revoked_at_ms: row.get(5)?,
            limits: AgentLimits::default(),
        },
        scope,
        row.get(6)?,
    ))
}

fn finish((mut t, scope, limits): Raw) -> Result<ClientToken, StoreError> {
    t.scope = scope
        .parse()
        .map_err(|e: TypesError| StoreError::Types(e))?;
    // Unreadable limits are an error, never "no limits".
    if let Some(json) = limits {
        t.limits = serde_json::from_str(&json)?;
    }
    Ok(t)
}

impl Store {
    /// Register a client whose token hashes to `token_hash` (lower-case hex).
    pub fn create_client_token(
        &self,
        name: &str,
        scope: ClientScope,
        token_hash: &str,
    ) -> Result<ClientToken, StoreError> {
        let id = ndm_types::JobId::new().to_string();
        let now = now_ms();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO client_tokens (id, name, scope, token_hash, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, name, scope.as_str(), token_hash, now],
        )?;
        Ok(ClientToken {
            id,
            name: name.to_owned(),
            scope,
            created_at_ms: now,
            last_used_ms: None,
            revoked_at_ms: None,
            limits: AgentLimits::default(),
        })
    }

    /// Replace an active agent's limits. Returns false if there is no such agent.
    pub fn set_agent_limits(&self, id: &str, limits: &AgentLimits) -> Result<bool, StoreError> {
        let conn = self.lock()?;
        let n = conn.execute(
            "UPDATE client_tokens SET limits_json = ?2
             WHERE id = ?1 AND scope = 'agent' AND revoked_at_ms IS NULL",
            params![id, serde_json::to_string(limits)?],
        )?;
        Ok(n > 0)
    }

    /// Remember that `client` asked for a job; `started`: its request created it.
    pub fn link_job_client(
        &self,
        job: JobId,
        client: &str,
        started: bool,
    ) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT OR IGNORE INTO job_clients (job_id, client, started) VALUES (?1, ?2, ?3)",
            params![job.to_string(), client, started],
        )?;
        Ok(())
    }

    /// Whether a request of an agent, or of the browser, created this job.
    pub fn started_by_agent(&self, job: JobId) -> Result<bool, StoreError> {
        let conn = self.lock()?;
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM job_clients WHERE job_id = ?1 AND started)",
            [job.to_string()],
            |r| r.get(0),
        )?)
    }

    /// `Some(started)` if `client` asked for this job.
    pub fn job_client(&self, job: JobId, client: &str) -> Result<Option<bool>, StoreError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                "SELECT started FROM job_clients WHERE job_id = ?1 AND client = ?2",
                params![job.to_string(), client],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The jobs `client` asked for.
    pub fn jobs_of_client(&self, client: &str) -> Result<HashSet<JobId>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT job_id FROM job_clients WHERE client = ?1")?;
        let rows = stmt.query_map([client], |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(r?.parse::<JobId>()?)).collect()
    }

    /// The *active* (not revoked) client whose token hashes to `token_hash`.
    /// Records the use at most once a minute, so authenticating is a read in the common case.
    pub fn authenticate_client_token(
        &self,
        token_hash: &str,
    ) -> Result<Option<ClientToken>, StoreError> {
        let conn = self.lock()?;
        let found = conn
            .query_row(
                &format!(
                    "SELECT {COLS} FROM client_tokens
                     WHERE token_hash = ?1 AND revoked_at_ms IS NULL"
                ),
                [token_hash],
                read,
            )
            .optional()?
            .map(finish)
            .transpose()?;
        if let Some(t) = &found {
            let now = now_ms();
            if t.last_used_ms.is_none_or(|l| now - l > 60_000) {
                conn.execute(
                    "UPDATE client_tokens SET last_used_ms = ?2 WHERE id = ?1",
                    params![t.id, now],
                )?;
            }
        }
        Ok(found)
    }

    /// Whether an active token with this hash exists (does not record a use).
    pub fn client_token_hash_is_active(&self, token_hash: &str) -> Result<bool, StoreError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                "SELECT 1 FROM client_tokens WHERE token_hash = ?1 AND revoked_at_ms IS NULL",
                [token_hash],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// All clients, oldest first (never the hashes).
    pub fn list_client_tokens(&self) -> Result<Vec<ClientToken>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLS} FROM client_tokens ORDER BY created_at_ms, rowid"
        ))?;
        let rows = stmt.query_map([], read)?;
        rows.map(|r| finish(r?)).collect()
    }

    /// Revoke one client by id. Returns false if there is no active client with that id.
    pub fn revoke_client_token(&self, id: &str) -> Result<bool, StoreError> {
        let conn = self.lock()?;
        let n = conn.execute(
            "UPDATE client_tokens SET revoked_at_ms = ?2 WHERE id = ?1 AND revoked_at_ms IS NULL",
            params![id, now_ms()],
        )?;
        Ok(n > 0)
    }

    /// Revoke every active client with this name (used to replace the bootstrap token).
    pub fn revoke_client_tokens_named(&self, name: &str) -> Result<usize, StoreError> {
        let conn = self.lock()?;
        Ok(conn.execute(
            "UPDATE client_tokens SET revoked_at_ms = ?2 WHERE name = ?1 AND revoked_at_ms IS NULL",
            params![name, now_ms()],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_authenticate_until_revoked() {
        let store = Store::open_in_memory().expect("store");
        let t = store
            .create_client_token("cli", ClientScope::Cli, "abc123")
            .expect("create");
        let got = store
            .authenticate_client_token("abc123")
            .expect("auth")
            .expect("found");
        assert_eq!(
            (got.id.as_str(), got.scope),
            (t.id.as_str(), ClientScope::Cli)
        );
        assert!(
            store
                .authenticate_client_token("nope")
                .expect("auth")
                .is_none()
        );
        assert!(store.revoke_client_token(&t.id).expect("revoke"));
        assert!(!store.revoke_client_token(&t.id).expect("again"));
        assert!(
            store
                .authenticate_client_token("abc123")
                .expect("auth")
                .is_none()
        );
        assert_eq!(store.list_client_tokens().expect("list").len(), 1);
        // The hash is unique even across revoked rows.
        assert!(
            store
                .create_client_token("x", ClientScope::Ui, "abc123")
                .is_err()
        );
    }
}
