//! What a cooperative download is about, signed by the device that started it.

use bytes::Bytes;
use serde::Serialize;
use url::Url;

use crate::id::{DeviceId, Identity, SwarmId};
use crate::message::{DecodeError, Reader, Writer};
use crate::piece::PieceGrid;

const VERSION: u8 = 1;
/// Signature algorithm 1: Ed25519. Others may follow (crypto agility, architecture §7.4).
const ALG_ED25519: u8 = 1;
const SIGN_CONTEXT: &str = "NDM-SWARM-MANIFEST-V1";
const ID_CONTEXT: &str = "ndm-swarm 2026-12 swarm id v1";

/// Longest address.
pub const MAX_URL: usize = 8 * 1024;
/// Longest `ETag` or `Last-Modified`.
pub const MAX_VALIDATOR: usize = 1024;
/// Most devices that should end up with the file.
pub const MAX_TARGETS: usize = 32;
/// Longest signed manifest.
pub(crate) const MAX_MANIFEST: usize = 16 * 1024;

/// Why a file cannot be downloaded by several devices together.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManifestError {
    /// Size unknown or zero.
    #[error("the size of the file is unknown or zero")]
    NoSize,
    /// The server cannot serve parts.
    #[error("the server does not serve parts of the file")]
    NoRanges,
    /// Neither `ETag` nor `Last-Modified`: nothing would tell two versions apart.
    #[error("the server gives neither ETag nor Last-Modified")]
    NoValidator,
    /// Address, validators or targets out of bounds.
    #[error("not usable for a cooperative download: {0}")]
    Invalid(&'static str),
}

/// The file at its original address, and which version of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    url: Url,
    size: u64,
    etag: Option<String>,
    last_modified: Option<String>,
}

/// `url` without what must not be shared or does not matter: user name, password, fragment.
pub(crate) fn shareable(mut url: Url) -> Url {
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    url
}

impl Source {
    /// Describe a file. A user name and password in `url` are left out: they are the
    /// originating device's own.
    pub fn new(
        url: Url,
        size: u64,
        etag: Option<String>,
        last_modified: Option<String>,
    ) -> Result<Self, ManifestError> {
        let url = shareable(url);
        if !matches!(url.scheme(), "http" | "https") || url.as_str().len() > MAX_URL {
            return Err(ManifestError::Invalid("address"));
        }
        if size == 0 {
            return Err(ManifestError::NoSize);
        }
        let (etag, last_modified) = (
            etag.filter(|v| !v.is_empty()),
            last_modified.filter(|v| !v.is_empty()),
        );
        if etag.is_none() && last_modified.is_none() {
            return Err(ManifestError::NoValidator);
        }
        if [&etag, &last_modified]
            .into_iter()
            .flatten()
            .any(|v| v.len() > MAX_VALIDATOR || v.chars().any(char::is_control))
        {
            return Err(ManifestError::Invalid("validator"));
        }
        Ok(Self {
            url,
            size,
            etag,
            last_modified,
        })
    }

    /// The address.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Size in bytes, never 0.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// `ETag`.
    pub fn etag(&self) -> Option<&str> {
        self.etag.as_deref()
    }

    /// `Last-Modified`.
    pub fn last_modified(&self) -> Option<&str> {
        self.last_modified.as_deref()
    }
}

/// A hash of the whole file that its publisher, or the user, gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExpectedDigest {
    /// SHA-256. Checking it means reading the finished file once.
    Sha256([u8; 32]),
    /// BLAKE3. Follows from the piece hashes.
    Blake3([u8; 32]),
}

/// One cooperative download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    source: Source,
    grid: PieceGrid,
    digest: Option<ExpectedDigest>,
    targets: Vec<DeviceId>,
    originator: DeviceId,
    nonce: [u8; 16],
}

impl Manifest {
    /// Plan a download of `source` that ends on `targets`, started by `originator`.
    pub fn new(
        source: Source,
        piece_size: u64,
        digest: Option<ExpectedDigest>,
        targets: Vec<DeviceId>,
        originator: DeviceId,
    ) -> Result<Self, ManifestError> {
        let grid =
            PieceGrid::new(source.size, piece_size).ok_or(ManifestError::Invalid("piece size"))?;
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| ManifestError::Invalid("no random numbers"))?;
        Self::checked(source, grid, digest, targets, originator, nonce)
    }

    fn checked(
        source: Source,
        grid: PieceGrid,
        digest: Option<ExpectedDigest>,
        targets: Vec<DeviceId>,
        originator: DeviceId,
        nonce: [u8; 16],
    ) -> Result<Self, ManifestError> {
        let mut unique = targets.clone();
        unique.sort_unstable();
        unique.dedup();
        if targets.is_empty() || targets.len() > MAX_TARGETS || unique.len() != targets.len() {
            return Err(ManifestError::Invalid("targets"));
        }
        Ok(Self {
            source,
            grid,
            digest,
            targets,
            originator,
            nonce,
        })
    }

    /// The file and its address.
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// How the file is cut.
    pub fn grid(&self) -> &PieceGrid {
        &self.grid
    }

    /// The publisher's digest, if one is known.
    pub fn digest(&self) -> Option<&ExpectedDigest> {
        self.digest.as_ref()
    }

    /// The devices that should end up with the file.
    pub fn targets(&self) -> &[DeviceId] {
        &self.targets
    }

    /// The device that started this.
    pub fn originator(&self) -> DeviceId {
        self.originator
    }

    /// Sign it. `me` must be the originator.
    pub fn sign(self, me: &dyn Identity) -> Result<SignedManifest, ManifestError> {
        if me.id() != self.originator {
            return Err(ManifestError::Invalid("signed by another device"));
        }
        let body = self.encode();
        let sig = me
            .sign(SIGN_CONTEXT, &body)
            .ok_or(ManifestError::Invalid("this device is in no group"))?;
        let mut w = Writer::default();
        w.u8(ALG_ED25519);
        w.bytes32(&body);
        w.raw(&sig);
        Ok(SignedManifest {
            id: swarm_id(&body),
            manifest: self,
            encoded: w.finish(),
        })
    }

    fn encode(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.u8(VERSION);
        w.raw(&self.nonce);
        w.raw(&self.originator.0);
        w.bytes32(self.source.url.as_str().as_bytes());
        w.u64(self.source.size);
        w.opt_str(self.source.etag());
        w.opt_str(self.source.last_modified());
        w.u8(self.grid.log2());
        match &self.digest {
            None => w.u8(0),
            Some(ExpectedDigest::Sha256(d)) => {
                w.u8(1);
                w.raw(d);
            }
            Some(ExpectedDigest::Blake3(d)) => {
                w.u8(2);
                w.raw(d);
            }
        }
        w.u8(u8::try_from(self.targets.len()).unwrap_or(u8::MAX));
        for t in &self.targets {
            w.raw(&t.0);
        }
        w.finish().to_vec()
    }

    fn decode(body: Bytes) -> Result<Self, DecodeError> {
        let bad = |_| DecodeError::Invalid("manifest");
        let mut r = Reader::new(body);
        if r.u8()? != VERSION {
            return Err(DecodeError::Version);
        }
        let nonce = r.array()?;
        let originator = DeviceId(r.array()?);
        let text = r.string32(MAX_URL)?;
        let url = Url::parse(&text).map_err(|_| DecodeError::Invalid("address"))?;
        let size = r.u64()?;
        let etag = r.opt_str(MAX_VALIDATOR)?;
        let last_modified = r.opt_str(MAX_VALIDATOR)?;
        let source = Source::new(url, size, etag, last_modified).map_err(bad)?;
        // One spelling only: what is checked is what was signed.
        if source.url.as_str() != text {
            return Err(DecodeError::Invalid("address"));
        }
        let grid = PieceGrid::from_log2(size, r.u8()?).ok_or(DecodeError::Invalid("piece size"))?;
        let digest = match r.u8()? {
            0 => None,
            1 => Some(ExpectedDigest::Sha256(r.array()?)),
            2 => Some(ExpectedDigest::Blake3(r.array()?)),
            _ => return Err(DecodeError::Invalid("digest kind")),
        };
        let n = r.u8()?;
        let targets = (0..n)
            .map(|_| r.array().map(DeviceId))
            .collect::<Result<_, _>>()?;
        r.end()?;
        Self::checked(source, grid, digest, targets, originator, nonce).map_err(bad)
    }
}

fn swarm_id(body: &[u8]) -> SwarmId {
    SwarmId(blake3::derive_key(ID_CONTEXT, body))
}

/// A manifest whose signature has been made or checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedManifest {
    manifest: Manifest,
    encoded: Bytes,
    id: SwarmId,
}

impl SignedManifest {
    /// Read a manifest and check that its originator, a member of the group, signed it.
    /// Whether that device may start downloads here is for the caller to check.
    pub fn decode(encoded: Bytes, me: &dyn Identity) -> Result<Self, DecodeError> {
        if encoded.len() > MAX_MANIFEST {
            return Err(DecodeError::TooLong);
        }
        let mut r = Reader::new(encoded.clone());
        if r.u8()? != ALG_ED25519 {
            return Err(DecodeError::Invalid("signature algorithm"));
        }
        let body = r.bytes32(MAX_MANIFEST)?;
        let sig = r.array()?;
        r.end()?;
        let manifest = Manifest::decode(body.clone())?;
        if !me.verify(manifest.originator, SIGN_CONTEXT, &body, &sig) {
            return Err(DecodeError::Signature);
        }
        Ok(Self {
            manifest,
            id: swarm_id(&body),
            encoded,
        })
    }

    /// The content without a look at the signature: for a file this device wrote itself.
    pub(crate) fn peek(encoded: Bytes) -> Option<Manifest> {
        let mut r = Reader::new(encoded);
        r.u8().ok()?;
        Manifest::decode(r.bytes32(MAX_MANIFEST).ok()?).ok()
    }

    /// The wire form.
    pub fn encoded(&self) -> &Bytes {
        &self.encoded
    }

    /// The content.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The name of this swarm.
    pub fn id(&self) -> SwarmId {
        self.id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::Keys;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    fn sample() -> (Keys, Manifest) {
        let key = Keys::group(&[[3; 32]]).remove(0);
        let source = Source::new(
            url("https://me:secret@example.org/a%20b?sig=1#frag"),
            100_000_000,
            Some("\"v1\"".into()),
            None,
        )
        .expect("source");
        let m = Manifest::new(
            source,
            8 << 20,
            Some(ExpectedDigest::Sha256([9; 32])),
            vec![key.id(), DeviceId([1; 16])],
            key.id(),
        )
        .expect("manifest");
        (key, m)
    }

    #[test]
    fn roundtrip_without_credentials() {
        let (key, m) = sample();
        assert_eq!(m.source().url().as_str(), "https://example.org/a%20b?sig=1");
        let signed = m.clone().sign(&key).expect("sign");
        let back = SignedManifest::decode(signed.encoded().clone(), &key).expect("decode");
        assert_eq!(back, signed);
        assert_eq!(back.manifest(), &m);
        assert_eq!(back.manifest().grid().count(), 12);
        let stranger = &Keys::group(&[[5; 32]])[0];
        let r = SignedManifest::decode(signed.encoded().clone(), stranger);
        assert_eq!(r, Err(DecodeError::Signature));
    }

    #[test]
    fn any_changed_byte_is_noticed() {
        let (key, m) = sample();
        let good = m.sign(&key).expect("sign").encoded().to_vec();
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 1;
            assert!(
                SignedManifest::decode(bad.into(), &key).is_err(),
                "byte {i}"
            );
            assert!(SignedManifest::decode(good[..i].to_vec().into(), &key).is_err());
        }
    }

    #[test]
    fn only_the_originator_signs() {
        let (_, m) = sample();
        assert!(m.sign(&Keys::group(&[[4; 32]]).remove(0)).is_err());
    }

    #[test]
    fn unsuitable_files() {
        let new = |u: &str, size, etag: Option<&str>| {
            Source::new(url(u), size, etag.map(str::to_owned), None)
        };
        assert_eq!(new("https://x/", 0, Some("a")), Err(ManifestError::NoSize));
        assert_eq!(new("https://x/", 1, None), Err(ManifestError::NoValidator));
        assert_eq!(
            new("https://x/", 1, Some("")),
            Err(ManifestError::NoValidator)
        );
        assert!(new("ftp://x/", 1, Some("a")).is_err());
        assert!(new("https://x/", 1, Some("a\nb")).is_err());
        let source = new("https://x/", 1, Some("a")).expect("source");
        let me = DeviceId([1; 16]);
        for targets in [vec![], vec![me, me], vec![me; MAX_TARGETS + 1]] {
            assert!(Manifest::new(source.clone(), 1024, None, targets, me).is_err());
        }
    }
}
