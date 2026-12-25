//! Index of the content-addressed cache: the `blobs` and `sources` tables.
//!
//! The store only records what exists; deciding where bytes live and moving
//! them is the engine's job (`ndm-engine::cas`).

use rusqlite::{OptionalExtension, params};

use crate::error::StoreError;
use crate::store::{Store, log_event, now_ms, to_i64, to_u64};

/// A cached blob, keyed by its BLAKE3 digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobRecord {
    /// BLAKE3, lower-case hex (the content address).
    pub digest: String,
    /// SHA-256, lower-case hex, when known.
    pub sha256: Option<String>,
    /// Size in bytes.
    pub size: u64,
    /// File holding the bytes.
    pub path: String,
    /// True if `path` is a user file indexed where it lies (never deleted by GC).
    pub in_place: bool,
    /// Modification time (unix ms) recorded for in-place files.
    pub mtime_ms: Option<i64>,
    /// Live readers; GC skips blobs with readers.
    pub refcount: u32,
    /// Last use (unix ms), for LRU eviction.
    pub last_used_ms: i64,
}

/// Dedup-index entry: a normalised source and the blob it produced, with the
/// validators seen when it was downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRecord {
    /// `ndm_types::source_key` of the source.
    pub source_key: String,
    /// Blob this source resolved to.
    pub blob_digest: Option<String>,
    /// `ETag` at download time.
    pub etag: Option<String>,
    /// `Last-Modified` at download time.
    pub last_modified: Option<String>,
    /// Size at download time.
    pub size: Option<u64>,
    /// URL after redirects.
    pub final_url: Option<String>,
    /// File name chosen at download time.
    pub filename: Option<String>,
    /// Unix ms of the last successful download or confirmation.
    pub updated_at_ms: i64,
}

const BLOB_COLS: &str =
    "digest, sha256, size, path, in_place, mtime_ms, refcount, last_used_ms FROM blobs";

fn read_blob(r: &rusqlite::Row<'_>) -> rusqlite::Result<BlobRecord> {
    Ok(BlobRecord {
        digest: r.get(0)?,
        sha256: r.get(1)?,
        size: to_u64(r.get(2)?),
        path: r.get(3)?,
        in_place: r.get::<_, i64>(4)? != 0,
        mtime_ms: r.get(5)?,
        refcount: u32::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
        last_used_ms: r.get(7)?,
    })
}

impl Store {
    /// Register a blob (and optionally the source that produced it) in one
    /// transaction. If the digest is already indexed the existing row is kept
    /// (and touched), except that a cache-owned blob replaces an in-place one.
    pub fn put_blob(
        &self,
        blob: &BlobRecord,
        source: Option<&SourceRecord>,
    ) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let existing: Option<bool> = tx
            .query_row(
                "SELECT in_place FROM blobs WHERE digest = ?1",
                [&blob.digest],
                |r| Ok(r.get::<_, i64>(0)? != 0),
            )
            .optional()?;
        let now = now_ms();
        match existing {
            None => {
                tx.execute(
                    "INSERT INTO blobs (digest, sha256, size, path, in_place, mtime_ms, refcount, last_used_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7)",
                    params![
                        blob.digest,
                        blob.sha256,
                        to_i64(blob.size),
                        blob.path,
                        i64::from(blob.in_place),
                        blob.mtime_ms,
                        now
                    ],
                )?;
            }
            Some(true) if !blob.in_place => {
                tx.execute(
                    "UPDATE blobs SET sha256 = ?2, size = ?3, path = ?4, in_place = 0,
                            mtime_ms = NULL, last_used_ms = ?5 WHERE digest = ?1",
                    params![blob.digest, blob.sha256, to_i64(blob.size), blob.path, now],
                )?;
            }
            Some(_) => {
                tx.execute(
                    "UPDATE blobs SET last_used_ms = ?2 WHERE digest = ?1",
                    params![blob.digest, now],
                )?;
            }
        }
        if let Some(s) = source {
            tx.execute(
                "INSERT INTO sources (source_key, blob_digest, etag, last_modified, size,
                                      final_url, filename, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(source_key) DO UPDATE SET
                    blob_digest = excluded.blob_digest, etag = excluded.etag,
                    last_modified = excluded.last_modified, size = excluded.size,
                    final_url = excluded.final_url, filename = excluded.filename,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    s.source_key,
                    s.blob_digest,
                    s.etag,
                    s.last_modified,
                    s.size.map(to_i64),
                    s.final_url,
                    s.filename,
                    now
                ],
            )?;
        }
        log_event(&tx, None, "cache", &format!("put {}", blob.digest))?;
        tx.commit()?;
        Ok(())
    }

    /// Blob by BLAKE3 digest.
    pub fn find_blob(&self, digest: &str) -> Result<Option<BlobRecord>, StoreError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                &format!("SELECT {BLOB_COLS} WHERE digest = ?1"),
                [digest],
                read_blob,
            )
            .optional()?)
    }

    /// A blob by SHA-256 (cache-owned ones first).
    pub fn find_blob_by_sha256(&self, sha256: &str) -> Result<Option<BlobRecord>, StoreError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                &format!("SELECT {BLOB_COLS} WHERE sha256 = ?1 ORDER BY in_place LIMIT 1"),
                [sha256],
                read_blob,
            )
            .optional()?)
    }

    /// Dedup-index row for a source.
    pub fn get_source(&self, key: &str) -> Result<Option<SourceRecord>, StoreError> {
        let conn = self.lock()?;
        Ok(conn
            .query_row(
                "SELECT source_key, blob_digest, etag, last_modified, size, final_url, filename,
                        updated_at_ms FROM sources WHERE source_key = ?1",
                [key],
                |r| {
                    Ok(SourceRecord {
                        source_key: r.get(0)?,
                        blob_digest: r.get(1)?,
                        etag: r.get(2)?,
                        last_modified: r.get(3)?,
                        size: r.get::<_, Option<i64>>(4)?.map(to_u64),
                        final_url: r.get(5)?,
                        filename: r.get(6)?,
                        updated_at_ms: r.get(7)?,
                    })
                },
            )
            .optional()?)
    }

    /// Mark a blob as just used (LRU) and confirm its source row as fresh.
    pub fn touch_blob(&self, digest: &str, source_key: Option<&str>) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let now = now_ms();
        tx.execute(
            "UPDATE blobs SET last_used_ms = ?2 WHERE digest = ?1",
            params![digest, now],
        )?;
        if let Some(k) = source_key {
            tx.execute(
                "UPDATE sources SET updated_at_ms = ?2 WHERE source_key = ?1",
                params![k, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Take (`+1`) or release (`-1`) a reader reference on a blob.
    pub fn blob_ref(&self, digest: &str, delta: i64) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE blobs SET refcount = MAX(0, refcount + ?2) WHERE digest = ?1",
            params![digest, delta],
        )?;
        Ok(())
    }

    /// Forget all reader references. Only valid while this process holds the
    /// driver lock: a reference can only be stale after a crash.
    pub fn reset_blob_refs(&self) -> Result<(), StoreError> {
        let conn = self.lock()?;
        conn.execute("UPDATE blobs SET refcount = 0 WHERE refcount != 0", [])?;
        Ok(())
    }

    /// Drop a blob from the index (sources pointing at it lose their link).
    pub fn delete_blob(&self, digest: &str) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM blobs WHERE digest = ?1", [digest])?;
        log_event(&tx, None, "cache", &format!("drop {digest}"))?;
        tx.commit()?;
        Ok(())
    }

    /// Every indexed blob, least recently used first.
    pub fn list_blobs(&self) -> Result<Vec<BlobRecord>, StoreError> {
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare(&format!("SELECT {BLOB_COLS} ORDER BY last_used_ms, digest"))?;
        let rows = stmt.query_map([], read_blob)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Replace the persisted `Resolved` of a job without touching its
    /// segments (used when only the chosen target path changes).
    pub fn set_resolved(
        &self,
        id: ndm_types::JobId,
        resolved: &ndm_types::Resolved,
    ) -> Result<(), StoreError> {
        let conn = self.lock()?;
        let n = conn.execute(
            "UPDATE jobs SET resolved_json = ?2, updated_at_ms = ?3 WHERE id = ?1",
            params![id.to_string(), serde_json::to_string(resolved)?, now_ms()],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(id));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blob(d: &str, in_place: bool) -> BlobRecord {
        BlobRecord {
            digest: d.into(),
            sha256: Some(format!("sha-{d}")),
            size: 10,
            path: format!("/cache/{d}"),
            in_place,
            mtime_ms: in_place.then_some(5),
            refcount: 0,
            last_used_ms: 0,
        }
    }

    fn src(key: &str, d: &str) -> SourceRecord {
        SourceRecord {
            source_key: key.into(),
            blob_digest: Some(d.into()),
            etag: Some("\"e\"".into()),
            last_modified: None,
            size: Some(10),
            final_url: None,
            filename: Some("f.bin".into()),
            updated_at_ms: 0,
        }
    }

    #[test]
    fn put_find_and_source_link() {
        let s = Store::open_in_memory().expect("store");
        s.put_blob(&blob("aa", false), Some(&src("k", "aa")))
            .expect("put");
        assert_eq!(s.find_blob("aa").expect("f").expect("some").size, 10);
        assert_eq!(
            s.find_blob_by_sha256("sha-aa")
                .expect("f")
                .expect("some")
                .digest,
            "aa"
        );
        let got = s.get_source("k").expect("g").expect("some");
        assert_eq!(got.blob_digest.as_deref(), Some("aa"));
        assert_eq!(got.filename.as_deref(), Some("f.bin"));
        // Deleting the blob unlinks the source instead of leaving a dangling digest.
        s.delete_blob("aa").expect("del");
        assert!(s.find_blob("aa").expect("f").is_none());
        assert_eq!(
            s.get_source("k").expect("g").expect("some").blob_digest,
            None
        );
    }

    #[test]
    fn cache_owned_replaces_in_place_but_not_vice_versa() {
        let s = Store::open_in_memory().expect("store");
        s.put_blob(&blob("aa", true), None).expect("put");
        s.put_blob(&blob("aa", false), None).expect("put2");
        assert!(!s.find_blob("aa").expect("f").expect("some").in_place);
        s.put_blob(&blob("aa", true), None).expect("put3");
        assert!(!s.find_blob("aa").expect("f").expect("some").in_place);
    }

    #[test]
    fn refs_and_lru_order() {
        let s = Store::open_in_memory().expect("store");
        s.put_blob(&blob("aa", false), None).expect("a");
        std::thread::sleep(std::time::Duration::from_millis(3));
        s.put_blob(&blob("bb", false), None).expect("b");
        std::thread::sleep(std::time::Duration::from_millis(3));
        s.touch_blob("aa", None).expect("touch");
        let order: Vec<_> = s
            .list_blobs()
            .expect("list")
            .into_iter()
            .map(|b| b.digest)
            .collect();
        assert_eq!(order, ["bb", "aa"]);
        s.blob_ref("aa", 1).expect("ref");
        assert_eq!(s.find_blob("aa").expect("f").expect("s").refcount, 1);
        s.reset_blob_refs().expect("reset");
        assert_eq!(s.find_blob("aa").expect("f").expect("s").refcount, 0);
    }
}
