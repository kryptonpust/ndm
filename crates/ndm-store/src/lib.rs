//! SQLite persistence for NDM (architecture §4.6).
//!
//! One file per profile, WAL mode, schema migrations in code. All multi-row
//! changes (state transitions, segment splits, finishing a job) happen inside
//! a single transaction, so after a crash the DB shows either the old or the
//! new state, never a mixture.
//!
//! The API is synchronous; each call is a short transaction. Async callers
//! may call it directly from a task or wrap it in `spawn_blocking`.

mod automation;
mod blobs;
mod error;
mod mesh;
mod migrations;
mod store;
mod tokens;

pub use blobs::{BlobRecord, SourceRecord};
pub use error::StoreError;
pub use mesh::PeerRecord;
pub use store::{EventRecord, JobRecord, SegmentRecord, Store, now_ms};
pub use tokens::ClientToken;
