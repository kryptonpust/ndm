//! Bearer tokens: generation, hashing and the bootstrap token file.
//!
//! A token is 32 random bytes (hex, prefixed `ndm_`). Only its SHA-256 is
//! stored (`client_tokens`); with 256 bits of entropy a fast hash cannot be
//! brute-forced, and lookup by hash needs no constant-time comparison.

use std::io;
use std::path::Path;

use ndm_proto::write_private_file;
use ndm_store::{ClientToken, Store, StoreError};
use ndm_types::ClientScope;
use sha2::{Digest, Sha256};

/// Name of the client created on first run.
pub const BOOTSTRAP_NAME: &str = "bootstrap";

/// A fresh random token.
pub fn generate_token() -> io::Result<String> {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw)
        .map_err(|e| io::Error::other(format!("no system randomness: {e}")))?;
    Ok(format!("ndm_{}", hex::encode(raw)))
}

/// Lower-case hex SHA-256 of a token (what the store keeps).
pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Register a new client and return it with its (only) plaintext token.
pub fn mint(
    store: &Store,
    name: &str,
    scope: ClientScope,
) -> Result<(ClientToken, String), StoreError> {
    let token = generate_token().map_err(StoreError::Io)?;
    let info = store.create_client_token(name, scope, &hash_token(&token))?;
    Ok((info, token))
}

/// Make sure the bootstrap token exists and its file is readable by the user
/// only. If the file is present and its token is still active nothing
/// changes; otherwise (first run, deleted file, revoked token) a new `ui`
/// token replaces the old bootstrap clients. Returns true if a token was written.
pub fn ensure_bootstrap_token(store: &Store, file: &Path) -> io::Result<bool> {
    if let Ok(existing) = std::fs::read_to_string(file)
        && store
            .client_token_hash_is_active(&hash_token(existing.trim()))
            .map_err(io::Error::other)?
    {
        return Ok(false);
    }
    store
        .revoke_client_tokens_named(BOOTSTRAP_NAME)
        .map_err(io::Error::other)?;
    let (_, token) = mint(store, BOOTSTRAP_NAME, ClientScope::Ui).map_err(io::Error::other)?;
    write_private_file(file, token.as_bytes())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_is_stable_until_the_file_disappears() {
        let dir = tempfile::tempdir().expect("tmp");
        let file = dir.path().join("cfg").join("bootstrap-token");
        let store = Store::open_in_memory().expect("store");
        assert!(ensure_bootstrap_token(&store, &file).expect("first"));
        let first = std::fs::read_to_string(&file).expect("read");
        assert!(first.starts_with("ndm_") && first.len() == 4 + 64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).expect("m").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let dmode = std::fs::metadata(file.parent().expect("p"))
                .expect("m")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dmode, 0o700);
        }
        assert!(!ensure_bootstrap_token(&store, &file).expect("second"));
        assert_eq!(std::fs::read_to_string(&file).expect("read"), first);
        std::fs::remove_file(&file).expect("rm");
        assert!(ensure_bootstrap_token(&store, &file).expect("third"));
        let second = std::fs::read_to_string(&file).expect("read");
        assert_ne!(first, second);
        let st = &store;
        assert!(
            st.authenticate_client_token(&hash_token(&first))
                .expect("a")
                .is_none()
        );
        assert!(
            st.authenticate_client_token(&hash_token(&second))
                .expect("a")
                .is_some()
        );
    }
}
