//! File checks (`docs/file-checks.md`): a finished download is compared with what its
//! own site publishes, either a manifest the site signed (trust on first use, with key
//! continuity) or a checksum file next to the download. Every signature is hybrid
//! (Ed25519 + ML-DSA-65, both must verify). Manifest format: `docs/publisher-manifest.md`;
//! library choice: `docs/publisher-crypto.md`.
//!
//! The crate name is from the first design (a key list NDM would have kept); nothing
//! here depends on anything NDM publishes. The verification functions are pure (clock,
//! pin and last-seen serial are arguments). Fetching is injected ([`Fetcher`]); the
//! engine supplies it. The hybrid primitives ([`canon`], [`SigningKeys`],
//! [`PublicKeys`], [`signing_input`], [`sign_body`], [`check_hybrid`]) are stable and
//! also used for other signed documents.

pub mod canon;
mod check;
mod checksums;
mod error;
mod file_check;
mod keys;
mod matching;
mod sign;
mod types;
mod verify;

pub use check::{
    Clock, FetchError, Fetched, Fetcher, MISS_TTL_SECS, MemoryPins, MemorySerials, MissCache,
    PinStore, SerialStore, SiteChecker, SiteOutcome, WELL_KNOWN_PATH, domain_of, origin_of,
    pin_key, serial_key, system_now,
};
pub use checksums::{
    Algo, Entry as ChecksumEntry, MAX_CHECKSUM_BYTES, MAX_REQUESTS, Sha512Source, SumsChecker,
    SumsOutcome, candidate_names, name_of, parse_checksums,
};
pub use error::PublisherError;
pub use file_check::{CheckOptions, FileChecker, SITE_DEADLINE, SUMS_DEADLINE, combine};
pub use keys::{
    ALG_ED25519, ALG_ML_DSA_65, PublicKeys, RawSignature, SigningKeys, Tag, signing_input,
};
pub use matching::{Download, Match, match_download};
pub use sign::{key_entry, sign_body, sign_manifest, sign_rotation};
pub use types::{
    Envelope, FileEntry, KeyEntry, ManifestBody, ManifestPublisher, Pin, RotationStatement,
    SCHEMA_MANIFEST, SCHEMA_ROTATION, SigEntry,
};
pub use verify::{
    CLOCK_SKEW_SECS, MAX_FILES, MAX_MANIFEST_BYTES, MAX_VALIDITY_SECS, Trust, TrustedKey,
    VerifiedManifest, check_dates, check_hybrid, check_serial, decode_key, looks_like_manifest,
    pin_after, signer_id, verify_manifest,
};
