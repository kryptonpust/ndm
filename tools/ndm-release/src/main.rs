//! `ndm-release`: the maintainers' tool for the signed update feed.
//!
//! ```text
//! ndm-release keygen  --out update-key.json          # offline, once; prints the public key
//! ndm-release pubkey  --key update-key.json          # the constants for UPDATE_KEYS
//! ndm-release feed    --key update-key.json --channel stable --version 0.2.0 \
//!     --base-url https://updates.example.org/ndm/0.2.0 \
//!     --notes-url https://example.org/ndm/0.2.0 \
//!     --artifact linux:x86_64:appimage:dist/NDM_0.2.0_x86_64.AppImage --out stable.json
//! ndm-release verify  --feed stable.json --key update-key.json --channel stable --dir dist
//! ```
//!
//! The key file holds the two private seeds (same format as `ndm-pubtool keygen`) and is
//! written with mode 0600. It is the *update* key, never the publisher root key; keep it
//! offline (`docs/updater.md`, "Release checklist").

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use clap::{Parser, Subcommand};
use ndm_publisher::{PublicKeys, SigningKeys};
use ndm_update::{Artifact, Channel, FeedBody, FeedCheck, SCHEMA_FEED, Version};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

/// Everything but the RFC 3986 unreserved characters is percent-encoded in file names.
const FILE_NAME: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
use serde_json::Value;
use sha2::{Digest as _, Sha256};

#[derive(Parser)]
#[command(name = "ndm-release", about = "Build and sign the NDM update feed")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Generate the update key (Ed25519 + ML-DSA-65); writes the private seeds to FILE (0600).
    Keygen {
        /// Where to write the private key file (must not exist).
        #[arg(long)]
        out: PathBuf,
    },
    /// Print the public key as the Rust constant for `ndm_update::UPDATE_KEYS`.
    Pubkey {
        /// Private key file.
        #[arg(long)]
        key: PathBuf,
    },
    /// Hash the artifacts, build the feed body and sign it.
    Feed {
        /// Private key file.
        #[arg(long)]
        key: PathBuf,
        /// `stable` or `beta`.
        #[arg(long, default_value = "stable")]
        channel: String,
        /// The release's semantic version.
        #[arg(long)]
        version: String,
        /// Folder URL the files will be served from (https); file names are appended.
        #[arg(long)]
        base_url: String,
        /// Release notes page (https).
        #[arg(long)]
        notes_url: String,
        /// `os:arch:format:path`, e.g. `linux:x86_64:appimage:dist/NDM.AppImage`; repeatable.
        #[arg(long = "artifact", required = true)]
        artifacts: Vec<String>,
        /// How long the feed stays valid; re-sign before it ends.
        #[arg(long, default_value_t = 400)]
        valid_days: i64,
        /// Lowest daemon API version the new app can drive (default: this build's).
        #[arg(long)]
        min_daemon_api: Option<u32>,
        /// Release time, Unix seconds (default: now).
        #[arg(long)]
        released_at: Option<i64>,
        /// Output feed file.
        #[arg(long)]
        out: PathBuf,
    },
    /// Verify a feed (both signatures, dates, channel) and, with `--dir`, the files.
    Verify {
        /// The feed file.
        #[arg(long)]
        feed: PathBuf,
        /// The update key: a private key file or `pubkey --json` output.
        #[arg(long)]
        key: PathBuf,
        /// Channel the feed must be for.
        #[arg(long, default_value = "stable")]
        channel: String,
        /// Folder holding the artifacts under their URL file names.
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

fn read_json(p: &Path) -> Result<Value> {
    let b = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
    serde_json::from_slice(&b).with_context(|| format!("parsing {}", p.display()))
}

fn seed(v: &Value, name: &str) -> Result<[u8; 32]> {
    let s = v[name].as_str().with_context(|| format!("no {name}"))?;
    B64.decode(s)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("{name} is not 32 bytes"))
}

fn load_key(p: &Path) -> Result<SigningKeys> {
    let v = read_json(p)?;
    Ok(SigningKeys::from_seeds(
        seed(&v, "ed25519_seed")?,
        seed(&v, "ml_dsa_seed")?,
    )?)
}

fn load_public(p: &Path) -> Result<PublicKeys> {
    let v = read_json(p)?;
    if v.get("ed25519_seed").is_some() {
        return Ok(load_key(p)?.public()?);
    }
    let get = |n: &str| {
        v[n].as_str()
            .map(str::to_owned)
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

fn constants(k: &PublicKeys) -> String {
    format!(
        "// key id {}\npub const UPDATE_KEYS: &[(&str, &str)] = &[(\n    \"{}\",\n    \"{}\",\n)];",
        k.key_id(),
        k.ed25519_b64(),
        k.ml_dsa_65_b64()
    )
}

/// `os:arch:format:path` to a hashed artifact whose URL is `base_url/<file name>`.
fn artifact(spec: &str, base_url: &str) -> Result<Artifact> {
    let mut it = spec.splitn(4, ':');
    let (Some(os), Some(arch), Some(format), Some(path)) =
        (it.next(), it.next(), it.next(), it.next())
    else {
        bail!("--artifact wants os:arch:format:path, got {spec:?}");
    };
    let path = Path::new(path);
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .with_context(|| format!("{} has no file name", path.display()))?;
    Ok(Artifact {
        os: os.into(),
        arch: arch.into(),
        format: format.into(),
        url: format!(
            "{}/{}",
            base_url.trim_end_matches('/'),
            utf8_percent_encode(name, FILE_NAME)
        ),
        size: bytes.len() as u64,
        sha256: hex::encode(Sha256::digest(&bytes)),
        blake3: blake3::hash(&bytes).to_hex().to_string(),
    })
}

fn parse_channel(s: &str) -> Result<Channel> {
    Channel::parse(s).with_context(|| format!("channel must be stable or beta, not {s:?}"))
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Keygen { out } => {
            let k = SigningKeys::generate()?;
            let (ed, ml) = k.seeds();
            let file = serde_json::json!({
                "comment": "PRIVATE NDM UPDATE key (Ed25519 + ML-DSA-65 seeds). Keep offline; never commit. Not the publisher root key.",
                "ed25519_seed": B64.encode(ed),
                "ml_dsa_seed": B64.encode(ml),
            });
            let mut b = serde_json::to_vec_pretty(&file)?;
            b.push(b'\n');
            write_new(&out, &b, true)?;
            println!("{}", constants(&k.public()?));
            eprintln!(
                "wrote the private update key to {} (mode 0600)",
                out.display()
            );
        }
        Cmd::Pubkey { key } => println!("{}", constants(&load_key(&key)?.public()?)),
        Cmd::Feed {
            key,
            channel,
            version,
            base_url,
            notes_url,
            artifacts,
            valid_days,
            min_daemon_api,
            released_at,
            out,
        } => {
            parse_channel(&channel)?;
            Version::parse(&version).with_context(|| format!("version {version:?}"))?;
            let released_at = released_at.unwrap_or_else(ndm_update::now);
            let body = FeedBody {
                schema: SCHEMA_FEED.into(),
                channel,
                version,
                released_at,
                expires_at: released_at + valid_days * 86_400,
                min_daemon_api: min_daemon_api.unwrap_or(ndm_proto::API_VERSION),
                artifacts: artifacts
                    .iter()
                    .map(|a| artifact(a, &base_url))
                    .collect::<Result<_>>()?,
                notes_url,
            };
            let bytes = ndm_update::sign_feed(&body, &load_key(&key)?)?;
            // Never publish what we would not accept ourselves.
            let pk = [load_key(&key)?.public()?];
            let current = Version::new(0, 0, 0);
            ndm_update::verify_feed(
                &bytes,
                &pk,
                &FeedCheck {
                    channel: parse_channel(&body.channel)?,
                    current: &current,
                    highest_seen: None,
                    now: released_at,
                },
            )?;
            std::fs::write(&out, &bytes).with_context(|| format!("writing {}", out.display()))?;
            eprintln!(
                "signed {} {} with {} file(s); valid until {}",
                body.channel,
                body.version,
                body.artifacts.len(),
                body.expires_at
            );
        }
        Cmd::Verify {
            feed,
            key,
            channel,
            dir,
        } => {
            let bytes = std::fs::read(&feed)?;
            let current = Version::new(0, 0, 0);
            let v = ndm_update::verify_feed(
                &bytes,
                &[load_public(&key)?],
                &FeedCheck {
                    channel: parse_channel(&channel)?,
                    current: &current,
                    highest_seen: None,
                    now: ndm_update::now(),
                },
            )?;
            if let Some(dir) = dir {
                for a in &v.body.artifacts {
                    let name = a.url.rsplit('/').next().unwrap_or_default();
                    let name = percent_encoding::percent_decode_str(name).decode_utf8()?;
                    let data = std::fs::read(dir.join(name.as_ref()))
                        .with_context(|| format!("reading {name} from {}", dir.display()))?;
                    if data.len() as u64 != a.size
                        || hex::encode(Sha256::digest(&data)) != a.sha256
                        || blake3::hash(&data).to_hex().as_str() != a.blake3
                    {
                        bail!("{name} does not match the feed");
                    }
                }
            }
            println!(
                "ok: {} {} ({} file(s)), both signatures verify",
                v.body.channel,
                v.version,
                v.body.artifacts.len()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_urls_are_the_base_plus_the_encoded_file_name_and_hashes_are_real() {
        let d = tempfile::tempdir().expect("tmp");
        let p = d.path().join("NDM 0.2.0 x86_64.AppImage");
        std::fs::write(&p, b"hello").expect("write");
        let a = artifact(
            &format!("linux:x86_64:appimage:{}", p.display()),
            "https://updates.example/ndm/0.2.0/",
        )
        .expect("artifact");
        assert_eq!(
            a.url,
            "https://updates.example/ndm/0.2.0/NDM%200.2.0%20x86_64.AppImage"
        );
        assert_eq!(a.size, 5);
        assert_eq!(
            a.sha256,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(a.blake3.len(), 64);
        assert!(artifact("linux:x86_64:appimage", "https://x").is_err());
    }

    #[test]
    fn a_built_feed_verifies_with_the_public_key_and_not_with_another() {
        let d = tempfile::tempdir().expect("tmp");
        let file = d.path().join("a.AppImage");
        std::fs::write(&file, b"payload").expect("write");
        let key = SigningKeys::generate().expect("key");
        let body = FeedBody {
            schema: SCHEMA_FEED.into(),
            channel: "stable".into(),
            version: "0.2.0".into(),
            released_at: 1_800_000_000,
            expires_at: 1_800_000_000 + 86_400,
            min_daemon_api: 1,
            artifacts: vec![
                artifact(
                    &format!("linux:x86_64:appimage:{}", file.display()),
                    "https://updates.example/ndm",
                )
                .expect("artifact"),
            ],
            notes_url: "https://example.org/n".into(),
        };
        let bytes = ndm_update::sign_feed(&body, &key).expect("sign");
        let current = Version::new(0, 1, 0);
        let chk = FeedCheck {
            channel: Channel::Stable,
            current: &current,
            highest_seen: None,
            now: 1_800_000_100,
        };
        let pk = key.public().expect("public");
        assert!(ndm_update::verify_feed(&bytes, &[pk], &chk).is_ok());
        let other = SigningKeys::generate()
            .expect("key")
            .public()
            .expect("public");
        assert!(ndm_update::verify_feed(&bytes, &[other], &chk).is_err());
    }
}
