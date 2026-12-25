use rusqlite_migration::{M, Migrations};

/// All schema migrations, in order. Never edit a released migration; append.
pub(crate) fn migrations() -> Migrations<'static> {
    Migrations::new(vec![
        M::up(
            r#"
        CREATE TABLE jobs (
            id            TEXT PRIMARY KEY,
            request_key   TEXT NOT NULL,
            request_json  TEXT NOT NULL,
            state         TEXT NOT NULL,
            state_json    TEXT NOT NULL,
            priority      INTEGER NOT NULL DEFAULT 0,
            resolved_json TEXT,
            created_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL
        );
        CREATE INDEX jobs_request_key ON jobs(request_key, created_at_ms);
        CREATE INDEX jobs_state ON jobs(state);

        -- Byte ranges [start, end) of a job; `done` bytes from `start` are
        -- written and flushed. `hash_state` is reserved for frontier-hasher
        -- checkpoints (not written yet).
        CREATE TABLE segments (
            job_id     TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
            start      INTEGER NOT NULL,
            "end"      INTEGER NOT NULL,
            done       INTEGER NOT NULL DEFAULT 0,
            hash_state BLOB,
            PRIMARY KEY (job_id, start),
            CHECK (start < "end" AND done >= 0 AND done <= "end" - start)
        );

        -- Content-addressed cache index (used from the CAS milestone item).
        CREATE TABLE blobs (
            digest       TEXT PRIMARY KEY,
            size         INTEGER NOT NULL,
            path         TEXT NOT NULL,
            refcount     INTEGER NOT NULL DEFAULT 0,
            last_used_ms INTEGER NOT NULL
        );

        -- Normalised source -> blob digest (dedup index).
        CREATE TABLE sources (
            source_key TEXT PRIMARY KEY,
            blob_digest TEXT REFERENCES blobs(digest) ON DELETE SET NULL,
            etag       TEXT,
            updated_at_ms INTEGER NOT NULL
        );

        CREATE TABLE receipts (
            job_id        TEXT PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
            receipt_json  TEXT NOT NULL,
            created_at_ms INTEGER NOT NULL
        );

        -- Append-only audit log.
        CREATE TABLE events (
            id       INTEGER PRIMARY KEY AUTOINCREMENT,
            job_id   TEXT,
            ts_ms    INTEGER NOT NULL,
            kind     TEXT NOT NULL,
            detail   TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX events_job ON events(job_id, id);

        CREATE TABLE settings (
            key     TEXT PRIMARY KEY,
            value   TEXT NOT NULL,
            version INTEGER NOT NULL DEFAULT 1
        );
        "#,
        ),
        M::up(
            r#"
        -- Content-addressed cache (M0 item 7). `digest` stays the BLAKE3 hex;
        -- SHA-256 is recorded too so `--sha256` lookups can hit.
        -- `in_place = 1`: the blob is a user file (path + size + mtime), never
        -- deleted by GC. `refcount` = number of live readers (reset at start).
        ALTER TABLE blobs ADD COLUMN sha256 TEXT;
        ALTER TABLE blobs ADD COLUMN in_place INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE blobs ADD COLUMN mtime_ms INTEGER;
        CREATE INDEX blobs_sha256 ON blobs(sha256);
        CREATE INDEX blobs_lru ON blobs(in_place, last_used_ms);

        ALTER TABLE sources ADD COLUMN last_modified TEXT;
        ALTER TABLE sources ADD COLUMN size INTEGER;
        ALTER TABLE sources ADD COLUMN final_url TEXT;
        ALTER TABLE sources ADD COLUMN filename TEXT;
        "#,
        ),
        M::up(
            r#"
        -- Frontier-hasher state (opaque to the store): the state covers the
        -- first `offset` bytes, which the same transaction's segments prove are
        -- on disk. Cleared whenever a job restarts from zero or finishes.
        CREATE TABLE hash_checkpoints (
            job_id TEXT PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
            offset INTEGER NOT NULL,
            state  BLOB NOT NULL
        );
        "#,
        ),
        M::up(
            r#"
        -- Local API clients (architecture §6.1, §8). Only a SHA-256 of the
        -- bearer token is stored; tokens are 256-bit random values, so a fast
        -- hash is enough. `scope` is ui | cli | agent.
        CREATE TABLE client_tokens (
            id            TEXT PRIMARY KEY,
            name          TEXT NOT NULL,
            scope         TEXT NOT NULL,
            token_hash    TEXT NOT NULL UNIQUE,
            created_at_ms INTEGER NOT NULL,
            last_used_ms  INTEGER,
            revoked_at_ms INTEGER
        );
        "#,
        ),
        M::up(
            r#"
        -- BitTorrent jobs: what the torrent contains and which files are
        -- selected (JSON, `TorrentJobState`), plus the resolved `.torrent`
        -- bytes so a restart does not need the swarm to re-send the metadata.
        CREATE TABLE torrent_jobs (
            job_id     TEXT PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
            state_json TEXT NOT NULL,
            metainfo   BLOB
        );
        "#,
        ),
        M::up(crate::automation::MIGRATION),
        M::up(
            r#"
        -- Agents: their limits (`AgentLimits` as JSON), and which clients asked for a
        -- job. `started` is 1 for the client whose request created it.
        ALTER TABLE client_tokens ADD COLUMN limits_json TEXT;
        CREATE TABLE job_clients (
            job_id  TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
            client  TEXT NOT NULL,
            started INTEGER NOT NULL,
            PRIMARY KEY (job_id, client)
        );
        CREATE INDEX job_clients_client ON job_clients(client);
        "#,
        ),
        M::up(crate::mesh::MIGRATION),
        M::up(
            r#"
        -- Jobs deleted before now left their links behind: in the index of the cache, which
        -- names no job (so all of it goes; it fills again), and in the details of the log.
        DELETE FROM sources;
        UPDATE events SET detail =
            CASE WHEN kind = 'mesh' AND json_valid(detail)
                 THEN json_set(detail, '$.detail', '') ELSE '' END
        WHERE job_id IS NOT NULL AND job_id NOT IN (SELECT id FROM jobs);
        "#,
        ),
    ])
}

#[cfg(test)]
mod tests {
    #[test]
    fn migrations_are_valid() {
        super::migrations().validate().expect("valid migrations");
    }
}
