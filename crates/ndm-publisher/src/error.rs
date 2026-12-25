//! Errors of parsing and verifying publisher documents. The text is meant to be shown
//! to a person (it ends up in a `check_failed` result), so it is plain words.

/// Why a manifest was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PublisherError {
    /// Not valid (strict) JSON, wrong shape, wrong sizes, unsupported schema.
    #[error("the file is malformed: {0}")]
    Malformed(String),
    /// A document is larger than the limit.
    #[error("the file is too large")]
    TooLarge,
    /// A required signature (`alg`) is absent.
    #[error("no {0} signature")]
    MissingSignature(&'static str),
    /// A signature does not verify.
    #[error("the {0} signature does not verify")]
    BadSignature(&'static str),
    /// The signing key is not one NDM trusts for the domain.
    #[error("signed by a key that is not trusted ({0})")]
    UnknownKey(String),
    /// A key's listed id does not match its bytes.
    #[error("a key id does not match its key")]
    KeyIdMismatch,
    /// The key was retired before the document was issued.
    #[error("signed by a key that was retired")]
    KeyRetired,
    /// `expires_at` has passed.
    #[error("it expired")]
    Expired,
    /// `issued_at` is in the future (beyond clock skew), or `expires_at` before it.
    #[error("its dates are not valid (is the clock right?)")]
    NotYetValid,
    /// The manifest names another domain than the site it was fetched from.
    #[error("it is for another domain ({0})")]
    WrongDomain(String),
    /// The serial is lower than one already accepted.
    #[error("it is older than one already seen (serial {got}, have seen {seen})")]
    Rollback {
        /// Serial in the document.
        got: u64,
        /// Highest serial accepted before.
        seen: u64,
    },
    /// A rotation statement is invalid.
    #[error("the key rotation is not valid: {0}")]
    BadRotation(String),
    /// Random numbers or a library call failed.
    #[error("{0}")]
    Crypto(String),
}
