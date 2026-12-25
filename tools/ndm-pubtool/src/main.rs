//! `ndm-pubtool`: for sites that publish a signed manifest at
//! `/.well-known/ndm-manifest.json` (see `docs/file-checks.md`): generate a hybrid key,
//! sign a manifest, sign a key rotation, and check a manifest the way NDM will.
//!
//! Key files hold the two private seeds and are written with mode 0600; they never
//! belong in a repository or on the web server. Public output is plain JSON on stdout.
//! NDM keeps no list of sites: nothing here needs registering anywhere.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use clap::{Parser, Subcommand};
use ndm_publisher::{
    Pin, PublicKeys, SigningKeys, Trust, key_entry, sign_manifest, sign_rotation, system_now,
    verify_manifest,
};
use serde_json::{Value, json};

#[derive(Parser)]
#[command(
    name = "ndm-pubtool",
    about = "Sign and check the manifest a site publishes for NDM's file checks"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Generate a hybrid (Ed25519 + ML-DSA-65) key; writes the private seeds to FILE (0600).
    Keygen {
        /// Where to write the private key file (must not exist).
        #[arg(long)]
        out: PathBuf,
    },
    /// Print the public half of a key file (a key entry).
    Pubkey {
        /// Private key file.
        #[arg(long)]
        key: PathBuf,
    },
    /// Sign a manifest body (JSON file) and write the manifest file.
    SignManifest {
        /// Private key file.
        #[arg(long)]
        key: PathBuf,
        /// Manifest body (the `body` object) as JSON.
        #[arg(long)]
        body: PathBuf,
        /// Output manifest file.
        #[arg(long)]
        out: PathBuf,
        /// A rotation object from `sign-rotation` to embed.
        #[arg(long)]
        rotation: Option<PathBuf>,
    },
    /// Sign a key-rotation statement with the old key.
    SignRotation {
        /// Private key file of the OLD key.
        #[arg(long)]
        key: PathBuf,
        /// The statement as JSON.
        #[arg(long)]
        statement: PathBuf,
        /// Output rotation object.
        #[arg(long)]
        out: PathBuf,
    },
    /// Check a manifest the way NDM does for DOMAIN (`host`, or `host:port`).
    VerifyManifest {
        /// Manifest file.
        #[arg(long)]
        file: PathBuf,
        /// The site the manifest is served from.
        #[arg(long)]
        domain: String,
        /// A key NDM would already have pinned for the site (a key file or `pubkey`
        /// output); without it the manifest is checked as a first sighting.
        #[arg(long)]
        pinned: Option<PathBuf>,
    },
}

fn read_json(p: &Path) -> Result<Value> {
    let b = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
    serde_json::from_slice(&b).with_context(|| format!("parsing {}", p.display()))
}

fn seed(v: &Value, name: &str) -> Result<[u8; 32]> {
    let s = v[name].as_str().with_context(|| format!("no {name}"))?;
    let b = B64.decode(s)?;
    b.try_into()
        .map_err(|_| anyhow::anyhow!("{name} is not 32 bytes"))
}

fn load_key(p: &Path) -> Result<SigningKeys> {
    let v = read_json(p)?;
    Ok(SigningKeys::from_seeds(
        seed(&v, "ed25519_seed")?,
        seed(&v, "ml_dsa_seed")?,
    )?)
}

/// A public key from a private key file or from `pubkey` output.
fn load_public(p: &Path) -> Result<PublicKeys> {
    let v = read_json(p)?;
    if v.get("ed25519_seed").is_some() {
        return Ok(load_key(p)?.public()?);
    }
    let get = |n: &str| {
        v[n].as_str()
            .map(str::to_string)
            .with_context(|| format!("no {n}"))
    };
    Ok(PublicKeys::from_b64(&get("ed25519")?, &get("ml_dsa_65")?)?)
}

fn write_new(p: &Path, bytes: &[u8], secret: bool) -> Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::OpenOptionsExt as _;
        o.mode(0o600);
    }
    let _ = secret;
    let mut f = o
        .open(p)
        .with_context(|| format!("creating {} (it must not exist)", p.display()))?;
    f.write_all(bytes)?;
    Ok(())
}

fn write_json(p: &Path, v: &Value) -> Result<()> {
    let mut b = serde_json::to_vec_pretty(v)?;
    b.push(b'\n');
    write_new(p, &b, false)
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Keygen { out } => {
            let k = SigningKeys::generate()?;
            let (ed, ml) = k.seeds();
            let file = json!({
                "comment": "PRIVATE hybrid signing key (Ed25519 + ML-DSA-65 seeds). Keep offline; never commit.",
                "ed25519_seed": B64.encode(ed),
                "ml_dsa_seed": B64.encode(ml),
            });
            let mut b = serde_json::to_vec_pretty(&file)?;
            b.push(b'\n');
            write_new(&out, &b, true)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&key_entry(&k.public()?, None))?
            );
            eprintln!("wrote private key to {} (mode 0600)", out.display());
        }
        Cmd::Pubkey { key } => {
            let k = load_key(&key)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&key_entry(&k.public()?, None))?
            );
        }
        Cmd::SignManifest {
            key,
            body,
            out,
            rotation,
        } => {
            let rot = rotation.map(|p| read_json(&p)).transpose()?;
            write_json(
                &out,
                &sign_manifest(&read_json(&body)?, &load_key(&key)?, rot.as_ref())?,
            )?;
        }
        Cmd::SignRotation {
            key,
            statement,
            out,
        } => {
            write_json(
                &out,
                &sign_rotation(&read_json(&statement)?, &load_key(&key)?)?,
            )?;
        }
        Cmd::VerifyManifest {
            file,
            domain,
            pinned,
        } => {
            let pin = match pinned {
                Some(p) => Some(Pin {
                    first_seen: system_now(),
                    keys: vec![key_entry(&load_public(&p)?, None)],
                }),
                None => None,
            };
            let m = verify_manifest(&std::fs::read(&file)?, &domain, pin.as_ref(), system_now())?;
            let trust = match &m.trust {
                Trust::FirstUse => "first sighting: NDM would pin this key".to_string(),
                Trust::Pinned => "signed by the pinned key".to_string(),
                Trust::Rotated { old_key_id } => {
                    format!("a valid handover from the pinned key {old_key_id}")
                }
                Trust::Changed => {
                    "NOT the pinned key and no valid handover: NDM would report a changed key"
                        .to_string()
                }
            };
            println!(
                "ok: {domain}, serial {}, {} file(s), signed by {}; {trust}",
                m.serial,
                m.files.len(),
                m.key.key_id
            );
        }
    }
    Ok(())
}
