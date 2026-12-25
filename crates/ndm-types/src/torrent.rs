//! BitTorrent data types shared by the engine, the API and the UIs.
//!
//! Pure data: parsing a magnet link and finding the info-hash of a `.torrent`
//! file need no BitTorrent library. The driver itself lives in `ndm-torrent`.

use serde::{Deserialize, Serialize};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;

use crate::error::TypesError;

/// Number of cells in a [`TorrentLive::piece_map`] at most.
pub const PIECE_MAP_CELLS: usize = 256;

/// One file of a torrent.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentFile {
    /// Position in the torrent (what `--select` and the select endpoint use).
    pub index: u32,
    /// Path inside the torrent, `/`-separated.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// Whether the file is downloaded.
    pub selected: bool,
    /// Downloaded before the files without this mark.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub first: bool,
}

/// What a torrent contains (known once the metadata is available).
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentInfo {
    /// Info-hash (v1, 40 hex digits).
    pub info_hash: String,
    /// Info-hash of the v2 (SHA-256) metadata, when the magnet link named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info_hash_v2: Option<String>,
    /// Torrent name (the folder name of a multi-file torrent).
    pub name: String,
    /// Bytes per piece (the last one may be shorter).
    pub piece_length: u32,
    /// Number of pieces.
    pub piece_count: u32,
    /// Total size of all files.
    pub total_size: u64,
    /// The private flag (no DHT / peer exchange).
    #[serde(default)]
    pub private: bool,
    /// The files, in torrent order.
    pub files: Vec<TorrentFile>,
}

impl TorrentInfo {
    /// True for a single-file torrent: its one file *is* the torrent name and
    /// sits directly in the destination folder. Any other torrent gets a
    /// folder of its own named after it.
    pub fn is_single_file(&self) -> bool {
        self.files.len() == 1 && self.files[0].path == self.name
    }

    /// Bytes of the selected files.
    pub fn selected_size(&self) -> u64 {
        self.files
            .iter()
            .filter(|f| f.selected)
            .map(|f| f.size)
            .sum()
    }

    /// Indices of the selected files.
    pub fn selected_indices(&self) -> Vec<u32> {
        self.files
            .iter()
            .filter(|f| f.selected)
            .map(|f| f.index)
            .collect()
    }

    /// The files to work on now: the selected ones marked `first` until they are there,
    /// then all selected ones. `file_done` is [`TorrentLive::file_done`].
    pub fn wanted_now(&self, file_done: &[u64]) -> Vec<u32> {
        let missing =
            |f: &TorrentFile| file_done.get(f.index as usize).copied().unwrap_or(0) < f.size;
        let first: Vec<u32> = self
            .files
            .iter()
            .filter(|f| f.selected && f.first && missing(f))
            .map(|f| f.index)
            .collect();
        if first.is_empty() {
            self.selected_indices()
        } else {
            first
        }
    }

    /// Verified bytes of the selected files.
    pub fn selected_done(&self, file_done: &[u64]) -> u64 {
        self.files
            .iter()
            .filter(|f| f.selected)
            .map(|f| {
                file_done
                    .get(f.index as usize)
                    .map_or(0, |d| (*d).min(f.size))
            })
            .sum()
    }

    /// Mark exactly `indices` as "download first". Unknown indices are an error.
    pub fn set_first(&mut self, indices: &[u32]) -> Result<(), TypesError> {
        self.known(indices)?;
        for f in &mut self.files {
            f.first = indices.contains(&f.index);
        }
        Ok(())
    }

    /// Mark exactly `indices` as selected. Unknown indices are an error.
    pub fn select(&mut self, indices: &[u32]) -> Result<(), TypesError> {
        self.known(indices)?;
        for f in &mut self.files {
            f.selected = indices.contains(&f.index);
        }
        Ok(())
    }

    fn known(&self, indices: &[u32]) -> Result<(), TypesError> {
        if let Some(bad) = indices
            .iter()
            .find(|i| !self.files.iter().any(|f| f.index == **i))
        {
            return Err(TypesError::InvalidValue(format!(
                "file {bad} does not exist (the torrent has {} files)",
                self.files.len()
            )));
        }
        Ok(())
    }
}

/// Live numbers of a running torrent (sent with every progress event).
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentLive {
    /// Connected peers.
    pub peers: u32,
    /// Of those, peers that have the whole torrent.
    pub seeds: u32,
    /// Download speed in bytes per second.
    pub down_bps: u64,
    /// Upload speed in bytes per second.
    pub up_bps: u64,
    /// Bytes uploaded to peers in this run.
    pub uploaded: u64,
    /// Verified bytes per file (same order as the files).
    pub file_done: Vec<u64>,
    /// How much of the torrent is there, in at most [`PIECE_MAP_CELLS`] cells:
    /// 0 = none of the pieces in the cell, 255 = all.
    pub piece_map: Vec<u8>,
    /// True while the torrent is being seeded after the download finished.
    #[serde(default)]
    pub seeding: bool,
}

/// The persisted part of a torrent job: what it contains and what is selected.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentJobState {
    /// The torrent and the current file selection.
    pub info: TorrentInfo,
    /// Verified bytes per file when the job last stopped.
    #[serde(default)]
    pub file_done: Vec<u64>,
}

/// One file in a torrent receipt.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptFile {
    /// Position in the torrent.
    pub index: u32,
    /// Path inside the torrent.
    pub path: String,
    /// Where the file is on disk.
    pub disk_path: String,
    /// Size in bytes.
    pub size: u64,
    /// SHA-256, lower-case hex. Empty (absent in JSON) when not computed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha256: String,
    /// BLAKE3, lower-case hex. Empty (absent in JSON) when not computed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub blake3: String,
}

/// The torrent part of a [`crate::Receipt`].
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentReceipt {
    /// Info-hash v1.
    pub info_hash: String,
    /// Info-hash v2, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info_hash_v2: Option<String>,
    /// Torrent name.
    pub name: String,
    /// Bytes per piece.
    pub piece_length: u32,
    /// Number of pieces.
    pub piece_count: u32,
    /// The downloaded files with their digests. Files that were not selected are absent.
    pub files: Vec<ReceiptFile>,
    /// Bytes uploaded to peers while this job ran.
    pub uploaded_bytes: u64,
}

/// When to stop seeding a finished torrent. With both `None` (the default)
/// the torrent is dropped from the swarm the moment the download finishes:
/// NDM uploads only while it downloads. Whichever limit is reached first ends seeding.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SeedPolicy {
    /// Seed until uploaded / downloaded reaches this many percent (100 = a share ratio of 1.0).
    pub ratio_percent: Option<u32>,
    /// Seed for at most this many minutes after finishing.
    pub minutes: Option<u32>,
}

impl SeedPolicy {
    /// True when the torrent is kept in the swarm after it finishes.
    pub fn seeds(&self) -> bool {
        self.ratio_percent.is_some() || self.minutes.is_some()
    }
}

/// A parsed magnet link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Magnet {
    /// Info-hash v1 (40 hex digits, lower case).
    pub info_hash: String,
    /// Info-hash v2 when the link has an `urn:btmh:` topic (hex of the SHA-256).
    pub info_hash_v2: Option<String>,
    /// The `dn` (display name) parameter.
    pub name: Option<String>,
}

impl Magnet {
    /// Parse a `magnet:?xt=urn:btih:...` link (hex or base32 info-hash).
    pub fn parse(uri: &str) -> Result<Self, TypesError> {
        let bad = |m: &str| TypesError::InvalidValue(format!("magnet link: {m}"));
        let query = uri
            .strip_prefix("magnet:?")
            .ok_or_else(|| bad("must start with magnet:?"))?;
        let mut v1 = None;
        let mut v2 = None;
        let mut name = None;
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            match k {
                "xt" => {
                    if let Some(h) = v.strip_prefix("urn:btih:") {
                        v1 = Some(parse_btih(h).ok_or_else(|| bad("bad btih info-hash"))?);
                    } else if let Some(h) = v.strip_prefix("urn:btmh:1220") {
                        v2 = Some(h.to_ascii_lowercase())
                            .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));
                    }
                }
                "dn" => name = Some(percent_decode(v)),
                _ => {}
            }
        }
        if v1.is_none() && v2.is_some() {
            return Err(TypesError::Unsupported(V2_ONLY.into()));
        }
        Ok(Self {
            info_hash: v1.ok_or_else(|| bad("no urn:btih: topic"))?,
            info_hash_v2: v2,
            name: name.filter(|n| !n.is_empty()),
        })
    }
}

fn parse_btih(h: &str) -> Option<String> {
    match h.len() {
        40 if h.bytes().all(|b| b.is_ascii_hexdigit()) => Some(h.to_ascii_lowercase()),
        32 => {
            // base32 (RFC 4648, no padding): 32 characters = 160 bits.
            let mut bits = 0u32;
            let mut have = 0;
            let mut out = Vec::with_capacity(20);
            for c in h.bytes() {
                let v = match c {
                    b'A'..=b'Z' => c - b'A',
                    b'a'..=b'z' => c - b'a',
                    b'2'..=b'7' => c - b'2' + 26,
                    _ => return None,
                };
                bits = ((bits << 5) | u32::from(v)) & 0xffff;
                have += 5;
                if have >= 8 {
                    have -= 8;
                    out.push(u8::try_from((bits >> have) & 0xff).ok()?);
                }
            }
            (out.len() == 20).then(|| hex(&out))
        }
        _ => None,
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let h = std::str::from_utf8(&b[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                match h {
                    Some(v) => {
                        out.push(v);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// What NDM says about a BitTorrent v2-only torrent (magnet link or file).
pub const V2_ONLY: &str = "This torrent uses BitTorrent v2 only, which NDM can't download yet.";

/// The info-hashes of a `.torrent` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetainfoHashes {
    /// SHA-1 of the `info` dictionary (what the swarm calls the torrent).
    pub v1: String,
    /// SHA-256 of the same bytes, for a hybrid v1+v2 torrent (`meta version` 2
    /// together with v1 `pieces`). `None` for a plain v1 torrent.
    pub v2: Option<String>,
}

/// The v1 info-hash of a `.torrent` file: SHA-1 of the bencoded `info`
/// dictionary exactly as it appears in the file. A v2-only torrent is an error.
pub fn info_hash_of_metainfo(file: &[u8]) -> Result<String, TypesError> {
    metainfo_hashes(file).map(|h| h.v1)
}

/// The info-hashes of a `.torrent` file, and whether it is one NDM can
/// download: plain v1 and hybrid v1+v2 torrents are (the swarm is the v1 one);
/// a v2-only torrent (no v1 `pieces`) is refused with [`V2_ONLY`].
pub fn metainfo_hashes(file: &[u8]) -> Result<MetainfoHashes, TypesError> {
    let bad = |m: &str| TypesError::InvalidValue(format!("torrent file: {m}"));
    let mut p = Scan { b: file, at: 0 };
    if p.byte() != Some(b'd') {
        return Err(bad("not a bencoded dictionary"));
    }
    p.at += 1;
    loop {
        match p.byte() {
            Some(b'e') => return Err(bad("no info dictionary")),
            None => return Err(bad("truncated")),
            _ => {}
        }
        let key = p.string().ok_or_else(|| bad("bad key"))?;
        let is_info = key == b"info";
        let start = p.at;
        p.skip_value(0).ok_or_else(|| bad("bad value"))?;
        if is_info {
            if file[start] != b'd' {
                return Err(bad("info is not a dictionary"));
            }
            let raw = &file[start..p.at];
            let shape = info_shape(raw).ok_or_else(|| bad("bad info dictionary"))?;
            if !shape.pieces && (shape.meta_version == Some(2) || shape.file_tree) {
                return Err(TypesError::Unsupported(V2_ONLY.into()));
            }
            let v2 = (shape.pieces && shape.meta_version == Some(2) && shape.file_tree)
                .then(|| hex(&Sha256::digest(raw)));
            return Ok(MetainfoHashes {
                v1: hex(&Sha1::digest(raw)),
                v2,
            });
        }
    }
}

/// Which of the keys that tell v1, v2 and hybrid torrents apart an `info` dictionary has.
struct InfoShape {
    pieces: bool,
    file_tree: bool,
    meta_version: Option<usize>,
}

fn info_shape(info: &[u8]) -> Option<InfoShape> {
    let mut p = Scan { b: info, at: 1 };
    let mut shape = InfoShape {
        pieces: false,
        file_tree: false,
        meta_version: None,
    };
    while p.byte()? != b'e' {
        let key = p.string()?.to_vec();
        match key.as_slice() {
            b"pieces" => shape.pieces = true,
            b"file tree" => shape.file_tree = true,
            b"meta version" if p.byte()? == b'i' => {
                p.at += 1;
                shape.meta_version = p.int_until(b'e');
                continue;
            }
            _ => {}
        }
        p.skip_value(0)?;
    }
    Some(shape)
}

struct Scan<'a> {
    b: &'a [u8],
    at: usize,
}

impl Scan<'_> {
    fn byte(&self) -> Option<u8> {
        self.b.get(self.at).copied()
    }

    fn int_until(&mut self, end: u8) -> Option<usize> {
        let start = self.at;
        while self.byte()? != end {
            self.at += 1;
        }
        let n = std::str::from_utf8(&self.b[start..self.at])
            .ok()?
            .parse()
            .ok()?;
        self.at += 1;
        Some(n)
    }

    fn string(&mut self) -> Option<&[u8]> {
        let len = self.int_until(b':')?;
        let end = self.at.checked_add(len)?;
        let s = self.b.get(self.at..end)?;
        self.at = end;
        Some(s)
    }

    fn skip_value(&mut self, depth: u32) -> Option<()> {
        if depth > 64 {
            return None;
        }
        match self.byte()? {
            b'i' => {
                self.at += 1;
                while self.byte()? != b'e' {
                    self.at += 1;
                }
                self.at += 1;
            }
            b'l' => {
                self.at += 1;
                while self.byte()? != b'e' {
                    self.skip_value(depth + 1)?;
                }
                self.at += 1;
            }
            b'd' => {
                self.at += 1;
                while self.byte()? != b'e' {
                    self.string()?;
                    self.skip_value(depth + 1)?;
                }
                self.at += 1;
            }
            b'0'..=b'9' => {
                self.string()?;
            }
            _ => return None,
        }
        Some(())
    }
}

/// A speed such as `2M`, `500K`, `1.5M`, `65536` or `2MB/s` in bytes per
/// second (K, M, G are 1024-based). `off`, `none`, `unlimited`, `0` and an empty
/// text mean no limit (`None`). Used by `ndm limit` and the details pane.
pub fn parse_rate(s: &str) -> Result<Option<u64>, TypesError> {
    let bad =
        || TypesError::InvalidValue(format!("{s:?} is not a speed (try 2M, 500K, 65536 or off)"));
    let t = s.trim().to_ascii_lowercase();
    if matches!(t.as_str(), "" | "off" | "none" | "unlimited" | "0") {
        return Ok(None);
    }
    let t = t.strip_suffix("/s").unwrap_or(&t);
    let t = t.strip_suffix('b').unwrap_or(t);
    let (num, mult) = match t.chars().last() {
        Some('k') => (&t[..t.len() - 1], 1u64 << 10),
        Some('m') => (&t[..t.len() - 1], 1 << 20),
        Some('g') => (&t[..t.len() - 1], 1 << 30),
        _ => (t, 1),
    };
    let v: f64 = num
        .trim()
        .parse()
        .ok()
        .filter(|v: &f64| v.is_finite() && *v > 0.0 && *v < 1e12)
        .ok_or_else(bad)?;
    // Whole bytes per second is the point; the value is positive and bounded.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let bytes = (v * mult as f64) as u64;
    if bytes == 0 {
        return Err(bad());
    }
    Ok(Some(bytes))
}

/// The text [`parse_rate`] reads back to the same value: the largest of
/// `G`, `M`, `K` that divides it, else plain bytes; empty for no limit.
pub fn rate_text(bps: Option<u64>) -> String {
    match bps {
        None => String::new(),
        Some(b) if b >= 1 << 30 && b % (1 << 30) == 0 => format!("{}G", b >> 30),
        Some(b) if b >= 1 << 20 && b % (1 << 20) == 0 => format!("{}M", b >> 20),
        Some(b) if b >= 1 << 10 && b % (1 << 10) == 0 => format!("{}K", b >> 10),
        Some(b) => b.to_string(),
    }
}

/// Parse a comma separated list such as `1,3,5-7` into file indices.
pub fn parse_selection(s: &str) -> Result<Vec<u32>, TypesError> {
    let bad = |p: &str| TypesError::InvalidValue(format!("file selection: bad item {p:?}"));
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b): (u32, u32) = (
                    a.trim().parse().map_err(|_| bad(part))?,
                    b.trim().parse().map_err(|_| bad(part))?,
                );
                if a > b || b - a > 100_000 {
                    return Err(bad(part));
                }
                out.extend(a..=b);
            }
            None => out.push(part.parse().map_err(|_| bad(part))?),
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnet_hex_and_base32_agree() {
        let hexed = Magnet::parse(
            "magnet:?xt=urn:btih:C12FE1C06BBA254A9DC9F519B335AA7C1367A88A&dn=My+File%21",
        )
        .expect("hex");
        assert_eq!(hexed.info_hash, "c12fe1c06bba254a9dc9f519b335aa7c1367a88a");
        assert_eq!(hexed.name.as_deref(), Some("My File!"));
        let b32 =
            Magnet::parse("magnet:?xt=urn:btih:YEX6DQDLXISUVHOJ6UM3GNNKPQJWPKEK").expect("b32");
        assert_eq!(b32.info_hash, hexed.info_hash);
    }

    #[test]
    fn magnet_rejects_garbage() {
        assert!(Magnet::parse("http://x/").is_err());
        assert!(Magnet::parse("magnet:?dn=x").is_err());
        assert!(Magnet::parse("magnet:?xt=urn:btih:zz").is_err());
    }

    #[test]
    fn info_hash_is_sha1_of_the_info_dict() {
        let file = b"d8:announce3:x:y4:infod4:name1:a6:lengthi3eee";
        let want = hex(&Sha1::digest(b"d4:name1:a6:lengthi3ee"));
        assert_eq!(info_hash_of_metainfo(file).expect("hash"), want);
        assert!(info_hash_of_metainfo(b"de").is_err());
        assert!(info_hash_of_metainfo(b"not bencode").is_err());
        assert!(info_hash_of_metainfo(b"d4:infoi3ee").is_err());
    }

    #[test]
    fn v2_only_and_hybrid_torrents_are_told_apart() {
        // v1 only: no v2 hash.
        let v1 =
            b"d4:infod6:lengthi3e4:name1:a12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee";
        let h = metainfo_hashes(v1).expect("v1");
        assert_eq!(h.v2, None);
        // hybrid: v1 pieces + meta version 2 + file tree: v1 hash (SHA-1) and SHA-256 of the same bytes.
        let info = b"d9:file treed1:ad0:d6:lengthi3eeee6:lengthi3e12:meta versioni2e4:name1:a12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
        let mut hybrid = b"d4:info".to_vec();
        hybrid.extend_from_slice(info);
        hybrid.push(b'e');
        let h = metainfo_hashes(&hybrid).expect("hybrid");
        assert_eq!(h.v1, hex(&Sha1::digest(info)));
        assert_eq!(h.v2, Some(hex(&Sha256::digest(info))));
        assert_eq!(info_hash_of_metainfo(&hybrid).expect("v1"), h.v1);
        // v2 only: no pieces.
        let v2 = b"d4:infod9:file treed1:ad0:d6:lengthi3eeee12:meta versioni2e4:name1:a12:piece lengthi16384eee";
        assert_eq!(
            metainfo_hashes(v2),
            Err(TypesError::Unsupported(V2_ONLY.into()))
        );
    }

    #[test]
    fn v2_only_magnet_is_refused_in_words() {
        let v2 = "magnet:?xt=urn:btmh:1220".to_string() + &"ab".repeat(32);
        assert_eq!(
            Magnet::parse(&v2),
            Err(TypesError::Unsupported(V2_ONLY.into()))
        );
        let hybrid = format!("magnet:?xt=urn:btih:{}&xt={}", "cd".repeat(20), &v2[11..]);
        let m = Magnet::parse(&hybrid).expect("hybrid");
        assert_eq!(m.info_hash, "cd".repeat(20));
        assert_eq!(m.info_hash_v2, Some("ab".repeat(32)));
    }

    #[test]
    fn speeds_parse_with_binary_suffixes_and_print_back() {
        assert_eq!(parse_rate("2M").expect("2M"), Some(2 << 20));
        assert_eq!(parse_rate("500k").expect("500k"), Some(500 << 10));
        assert_eq!(parse_rate("1.5M").expect("1.5M"), Some(3 << 19));
        assert_eq!(parse_rate("65536").expect("plain"), Some(65536));
        assert_eq!(parse_rate("2MB/s").expect("MB/s"), Some(2 << 20));
        assert_eq!(parse_rate("off").expect("off"), None);
        assert_eq!(parse_rate(" Unlimited ").expect("unl"), None);
        assert_eq!(parse_rate("").expect("empty"), None);
        for bad in ["fast", "-3M", "M", "1e99", "0.0001"] {
            assert!(parse_rate(bad).is_err(), "{bad}");
        }
        for v in [
            None,
            Some(500 << 10),
            Some(2 << 20),
            Some(3 << 30),
            Some(1500),
        ] {
            assert_eq!(parse_rate(&rate_text(v)).expect("round trip"), v);
        }
        assert_eq!(rate_text(Some(2 << 20)), "2M");
    }

    #[test]
    fn selection_lists_and_ranges() {
        assert_eq!(parse_selection("1,3").expect("sel"), vec![1, 3]);
        assert_eq!(parse_selection("0, 2-4,3").expect("sel"), vec![0, 2, 3, 4]);
        assert!(parse_selection("a").is_err());
        assert!(parse_selection("5-2").is_err());
    }

    #[test]
    fn selecting_validates_indices() {
        let mut info = TorrentInfo {
            info_hash: "00".repeat(20),
            info_hash_v2: None,
            name: "t".into(),
            piece_length: 16384,
            piece_count: 2,
            total_size: 30,
            private: false,
            files: (0..3)
                .map(|i| TorrentFile {
                    index: i,
                    path: format!("f{i}"),
                    size: 10,
                    selected: true,
                    first: false,
                })
                .collect(),
        };
        info.select(&[0, 2]).expect("select");
        assert_eq!(info.selected_indices(), vec![0, 2]);
        assert_eq!(info.selected_size(), 20);
        assert!(info.select(&[3]).is_err());
    }
}
