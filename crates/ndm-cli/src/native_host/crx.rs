//! Packing the extension as a signed `.crx` file (version 3 of the format).
//!
//! The key is made on this computer and never leaves it. One key for everybody would have to be
//! kept secret for ever: whoever had it could publish an "update" under the same id.

use anyhow::{Result, anyhow};
use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::encoding::{AsDer, PublicKeyX509Der};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};

/// A signing key and the extension id that follows from it.
pub struct Key {
    pair: EcdsaKeyPair,
    public: Vec<u8>,
}

impl Key {
    /// A new key, and its private half to store.
    pub fn generate() -> Result<(Key, Vec<u8>)> {
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING)
            .map_err(|_| anyhow!("couldn't make a key for the extension"))?;
        let private = pair
            .to_pkcs8v1()
            .map_err(|_| anyhow!("couldn't store the extension's key"))?
            .as_ref()
            .to_vec();
        Ok((Self::new(pair)?, private))
    }

    /// A key stored earlier.
    pub fn load(private: &[u8]) -> Result<Key> {
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, private)
            .map_err(|_| anyhow!("the extension's key can't be read"))?;
        Self::new(pair)
    }

    fn new(pair: EcdsaKeyPair) -> Result<Key> {
        let der: PublicKeyX509Der<'_> = pair
            .public_key()
            .as_der()
            .map_err(|_| anyhow!("the extension's key has no public half"))?;
        let public = der.as_ref().to_vec();
        Ok(Key { pair, public })
    }

    fn raw_id(&self) -> Vec<u8> {
        digest(&SHA256, &self.public).as_ref()[..16].to_vec()
    }

    /// The id a browser gives an extension signed with this key.
    pub fn id(&self) -> String {
        self.raw_id()
            .iter()
            .flat_map(|b| [b >> 4, b & 15])
            .map(|n| char::from(b'a' + n))
            .collect()
    }

    /// Pack `files` (path, contents) into a `.crx`.
    pub fn pack(&self, files: &[(&str, Vec<u8>)]) -> Result<Vec<u8>> {
        let zip = zip(files)?;
        let signed_data = field(1, &self.raw_id())?;
        let mut message = b"CRX3 SignedData\0".to_vec();
        message.extend(size(signed_data.len())?);
        message.extend(&signed_data);
        message.extend(&zip);
        let signature = self
            .pair
            .sign(&SystemRandom::new(), &message)
            .map_err(|_| anyhow!("couldn't sign the extension"))?;
        let mut proof = field(1, &self.public)?;
        proof.extend(field(2, signature.as_ref())?);
        // CrxFileHeader: sha256_with_ecdsa = 3, signed_header_data = 10000.
        let mut header = field(3, &proof)?;
        header.extend(field(10_000, &signed_data)?);
        let mut out = b"Cr24".to_vec();
        out.extend(3u32.to_le_bytes());
        out.extend(size(header.len())?);
        out.extend(header);
        out.extend(zip);
        Ok(out)
    }
}

fn size(n: usize) -> Result<[u8; 4]> {
    Ok(u32::try_from(n)?.to_le_bytes())
}

fn varint(mut n: u32, out: &mut Vec<u8>) {
    while n >= 0x80 {
        out.push((n & 0x7f) as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// A protobuf field holding bytes.
fn field(number: u32, bytes: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(bytes.len() + 8);
    varint(number << 3 | 2, &mut out);
    varint(u32::try_from(bytes.len())?, &mut out);
    out.extend(bytes);
    Ok(out)
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |mut crc, b| {
        crc ^= u32::from(*b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
        crc
    })
}

/// A zip archive of the files as they are, not compressed.
fn zip(files: &[(&str, Vec<u8>)]) -> Result<Vec<u8>> {
    let (mut out, mut index) = (Vec::new(), Vec::new());
    for (name, bytes) in files {
        let at = size(out.len())?;
        // Version 2.0, names in UTF-8, stored, 1 January 1980.
        let mut common = vec![20, 0, 0, 8, 0, 0, 0, 0, 0x21, 0];
        common.extend(crc32(bytes).to_le_bytes());
        common.extend(size(bytes.len())?);
        common.extend(size(bytes.len())?);
        common.extend(u16::try_from(name.len())?.to_le_bytes());
        common.extend([0, 0]);
        out.extend(b"PK\x03\x04");
        out.extend(&common);
        out.extend(name.as_bytes());
        out.extend(bytes);
        index.extend(b"PK\x01\x02\x14\x00");
        index.extend(&common);
        index.extend([0; 10]); // no comment, first disk, no attributes
        index.extend(at);
        index.extend(name.as_bytes());
    }
    let count = u16::try_from(files.len())?.to_le_bytes();
    let start = size(out.len())?;
    let index_size = size(index.len())?;
    out.extend(index);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(count);
    out.extend(count);
    out.extend(index_size);
    out.extend(start);
    out.extend([0, 0]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};

    use super::*;

    #[test]
    fn crc_of_the_usual_check_text() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn a_stored_key_gives_the_same_id() {
        let (key, private) = Key::generate().expect("key");
        let again = Key::load(&private).expect("load");
        assert_eq!(key.id(), again.id());
        assert_eq!(key.id().len(), 32);
        assert!(key.id().bytes().all(|b| (b'a'..=b'p').contains(&b)));
        assert_ne!(key.id(), Key::generate().expect("key").0.id());
        assert!(Key::load(b"nonsense").is_err());
    }

    #[test]
    fn the_signature_covers_the_id_and_the_archive() {
        let (key, _) = Key::generate().expect("key");
        let crx = key.pack(&[("a.txt", b"hello".to_vec())]).expect("pack");
        assert_eq!(&crx[..8], b"Cr24\x03\0\0\0");
        let header = u32::from_le_bytes(crx[8..12].try_into().expect("4")) as usize;
        let (head, archive) = crx[12..].split_at(header);
        assert_eq!(&archive[..4], b"PK\x03\x04");
        let signed = field(1, &key.raw_id()).expect("field");
        assert!(head.ends_with(&signed));
        // proof tag and size, key tag and size, key, signature tag and size, signature
        let public = &head[5..5 + key.public.len()];
        assert_eq!(public, key.public);
        let at = 5 + key.public.len();
        let len = usize::from(head[at + 1]);
        let mut message = b"CRX3 SignedData\0".to_vec();
        message.extend(size(signed.len()).expect("size"));
        message.extend(&signed);
        message.extend(archive);
        let verify = |m: &[u8]| {
            UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, key.pair.public_key().as_ref())
                .verify(m, &head[at + 2..at + 2 + len])
        };
        verify(&message).expect("signed");
        message.push(0);
        assert!(verify(&message).is_err());
    }
}
