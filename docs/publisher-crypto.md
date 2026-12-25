# Signature libraries (site manifests, later the update feed)

Checked 2026-12-19 against crates.io and the source in our build tree. Principle: adopt reputable, permissively licensed crypto; never write primitives. Our own code only does canonical JSON and the hybrid "both must verify" rule.

| Candidate | Version | Licence | Notes | Decision |
|---|---|---|---|---|
| **aws-lc-rs** (ML-DSA-65) | 1.20.0 (already in `Cargo.lock` for rustls, with `aws-lc-sys` 0.48) | ISC AND (Apache-2.0 OR ISC); `aws-lc-sys` also OpenSSL (already allowed in `deny.toml`) | ML-DSA-44/65/87 keygen, sign, verify (`signature::ML_DSA_65`, `ML_DSA_65_SIGNING`, `PqdsaKeyPair`) are public API, **not** behind the `unstable` module or a feature in 1.20. AWS-LC is the library behind rustls' default provider, maintained by AWS. Adds no new dependency | **Chosen for ML-DSA-65** |
| ed25519-dalek | 3.0.0 | BSD-3-Clause | Pure Rust, widely used, MSRV 1.85, `verify_strict` rejects malleable signatures. Adds `curve25519-dalek` | **Chosen for Ed25519** |
| aws-lc-rs Ed25519 | same crate | same | Would avoid ed25519-dalek, but then both halves of the hybrid come from one C library | Rejected: independent implementations mean one library's bug does not break both halves, and the architecture already names ed25519-dalek |
| RustCrypto `ml-dsa` | 0.1.3 | Apache-2.0 OR MIT | Pure Rust, not audited; the architecture notes 2026 verification bugs | Rejected until audited |
| libcrux ML-DSA | — | Apache-2.0 | Formally verified, but a new dependency tree for something aws-lc-rs already ships | Kept as the fallback if aws-lc-rs' ML-DSA API ever changes |

Key and signature sizes (enforced on parse): Ed25519 public key 32 bytes, signature 64; ML-DSA-65 public key 1952 bytes (raw FIPS 204 encoding), signature 3309. Private keys are kept as 32-byte seeds (the Ed25519 seed and the ML-DSA seed `xi`), which both libraries can expand deterministically.

Both libraries are used only through their safe APIs; `unsafe` stays forbidden in our crates.
