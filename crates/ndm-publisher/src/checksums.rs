//! Checksum files published next to a download (`name.sha256`, `SHA256SUMS`, ...): no
//! keys involved, so all this proves is that the file matches what the same host
//! publishes beside it. Parsing is pure; fetching is injected ([`Fetcher`]).

use std::sync::Arc;

use async_trait::async_trait;
use url::Url;

use crate::check::{Clock, FetchError, Fetched, Fetcher, MissCache, domain_of, origin_of};
use crate::matching::Download;

/// Largest checksum file read.
pub const MAX_CHECKSUM_BYTES: usize = 1 << 20;
/// Most requests one check makes.
pub const MAX_REQUESTS: usize = 4;

/// Where to get the SHA-512 of the finished file. Only asked when a checksum file
/// lists one (SHA-512 is not computed during the download).
#[async_trait]
pub trait Sha512Source: Send + Sync {
    /// Lower-case hex SHA-512 of the file, or why it could not be computed.
    async fn sha512(&self) -> Result<String, String>;

    /// Lower-case hex SHA-256 and BLAKE3 of the file. Only asked when
    /// [`Download::sha256`] is empty (they were not computed during the download)
    /// and the site publishes something to compare them with.
    async fn sha256_and_blake3(&self) -> Result<(String, String), String> {
        Err("the file's checksums are not known".into())
    }
}

/// A hash algorithm of a checksum file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algo {
    /// 64 hex digits.
    Sha256,
    /// 128 hex digits.
    Sha512,
}

impl Algo {
    /// `sha256` / `sha512`.
    pub fn id(self) -> &'static str {
        match self {
            Algo::Sha256 => "sha256",
            Algo::Sha512 => "sha512",
        }
    }
    /// `SHA-256` / `SHA-512`, for words.
    pub fn label(self) -> &'static str {
        match self {
            Algo::Sha256 => "SHA-256",
            Algo::Sha512 => "SHA-512",
        }
    }
    fn hex_len(self) -> usize {
        match self {
            Algo::Sha256 => 64,
            Algo::Sha512 => 128,
        }
    }
}

/// One line of a checksum file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The algorithm.
    pub algo: Algo,
    /// Lower-case hex digest.
    pub hex: String,
    /// The file name the line is about (`None` for a bare hash).
    pub name: Option<String>,
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn algo_of_hex(h: &str) -> Option<Algo> {
    if !is_hex(h) {
        return None;
    }
    match h.len() {
        64 => Some(Algo::Sha256),
        128 => Some(Algo::Sha512),
        _ => None,
    }
}

/// `SHA256 (name) = hex`
fn parse_bsd(line: &str) -> Option<Entry> {
    let (label, rest) = line.split_once(' ')?;
    let algo = match label.to_ascii_uppercase().as_str() {
        "SHA256" | "SHA-256" => Algo::Sha256,
        "SHA512" | "SHA-512" => Algo::Sha512,
        _ => return None,
    };
    let inner = rest.strip_prefix('(')?;
    let close = inner.rfind(')')?;
    let name = &inner[..close];
    let hex = inner[close + 1..].trim().strip_prefix('=')?.trim();
    if name.is_empty() || hex.len() != algo.hex_len() || !is_hex(hex) {
        return None;
    }
    Some(Entry {
        algo,
        hex: hex.to_ascii_lowercase(),
        name: Some(name.to_string()),
    })
}

/// `hex  name` or `hex *name` (GNU coreutils)
fn parse_gnu(line: &str) -> Option<Entry> {
    let (hex, rest) = line.split_once(char::is_whitespace)?;
    let algo = algo_of_hex(hex)?;
    let name = rest
        .strip_prefix(['*', ' '])
        .unwrap_or(rest)
        .trim_start_matches(' ');
    if name.is_empty() {
        return None;
    }
    Some(Entry {
        algo,
        hex: hex.to_ascii_lowercase(),
        name: Some(name.to_string()),
    })
}

/// The entries of a checksum file: GNU (`hex  name`, `hex *name`) and BSD
/// (`SHA256 (name) = hex`) lines, `#` comments and unparseable lines ignored; and, when
/// `sidecar` (the file is `name.sha256` and the like), a file that is nothing but one
/// bare hash. A bare hash in a shared file such as `SHA256SUMS` proves nothing and is
/// not accepted.
pub fn parse_checksums(text: &str, sidecar: bool) -> Vec<Entry> {
    let whole = text.trim();
    if sidecar && let Some(algo) = algo_of_hex(whole) {
        return vec![Entry {
            algo,
            hex: whole.to_ascii_lowercase(),
            name: None,
        }];
    }
    text.lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .filter_map(|l| parse_bsd(l).or_else(|| parse_gnu(l)))
        .collect()
}

/// The file name a URL's path ends with (percent-decoded), or `None` for a path that
/// ends in `/`.
pub fn name_of(url: &Url) -> Option<String> {
    let last = url.path_segments()?.next_back()?;
    if last.is_empty() {
        return None;
    }
    let name = percent_decode(last);
    (!name.is_empty() && !name.contains(['/', '\\', '\0'])).then_some(name)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(hex) = s.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The names looked for beside `name`, in order.
pub fn candidate_names(name: &str) -> Vec<String> {
    vec![
        format!("{name}.sha256"),
        format!("{name}.sha256sum"),
        format!("{name}.sha512"),
        "SHA256SUMS".into(),
        "SHA512SUMS".into(),
        "sha256sums.txt".into(),
    ]
}

/// The directory URL of `requested` (`scheme://host[:port]/dir/`, no query or user
/// info) and the file name.
fn directory_and_name(requested: &Url) -> Option<(Url, String)> {
    let name = name_of(requested)?;
    let mut dir = origin_of(requested)?;
    let path = requested.path();
    let cut = path.rfind('/')?;
    dir.set_path(&path[..=cut]);
    Some((dir, name))
}

/// What the checksum-file check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SumsOutcome {
    /// The file matches the published checksum.
    Match {
        /// `sha256` or `sha512`.
        algo: &'static str,
        /// The checksum file read.
        source_url: String,
    },
    /// The checksum file lists this file and the digest differs.
    Mismatch(String),
    /// Could not be completed (said only when the person asked).
    Failed(String),
    /// No checksum file, or none that lists this file.
    Nothing,
}

fn short(h: &str) -> String {
    format!("{}…", &h[..12.min(h.len())])
}

/// Checks downloads against checksum files beside them.
pub struct SumsChecker {
    fetcher: Arc<dyn Fetcher>,
    misses: MissCache,
    deadline: std::time::Duration,
}

/// The checksum file that decided: where it was, and its lines for this file's name.
struct Found {
    /// The candidate's file name (`SHA256SUMS`).
    file: String,
    url: Url,
    mine: Vec<Entry>,
}

impl SumsChecker {
    /// A checker reading time from `clock`; the fetching is limited to
    /// [`crate::SUMS_DEADLINE`] (see [`SumsChecker::with_deadline`]).
    pub fn new(fetcher: Arc<dyn Fetcher>, clock: Clock) -> Self {
        Self {
            fetcher,
            misses: MissCache::new(clock),
            deadline: crate::file_check::SUMS_DEADLINE,
        }
    }

    /// Give the requests of one check this long in all. The SHA-512 of the finished
    /// file (a re-read of it) is not counted: how long that takes depends on the file,
    /// not on the host.
    #[must_use]
    pub fn with_deadline(mut self, deadline: std::time::Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// Look for a checksum file beside `d` and compare. The candidates are tried in
    /// order, at most [`MAX_REQUESTS`] requests per check; a candidate remembered as
    /// missing in the last 24 h costs no request. A person asking again (`force`) asks
    /// the candidates not remembered as missing first, then the remembered ones with
    /// the requests left. The first that exists decides: if it lists other files but not
    /// this one the answer is [`SumsOutcome::Nothing`]. A "file" with no checksum line
    /// in it at all (an HTML "not found" page served with status 200, say) does not
    /// exist as far as this is concerned: it is remembered as missing and the search
    /// goes on.
    pub async fn check(&self, d: &Download<'_>, force: bool) -> SumsOutcome {
        let Some((dir, name)) = directory_and_name(d.requested_url) else {
            return SumsOutcome::Nothing;
        };
        let found = match tokio::time::timeout(self.deadline, self.find(&dir, &name, force)).await {
            Ok(Ok(Some(f))) => f,
            Ok(Ok(None)) => return SumsOutcome::Nothing,
            Ok(Err(outcome)) => return outcome,
            Err(_) if force => return SumsOutcome::Failed("the check took too long".into()),
            Err(_) => return SumsOutcome::Nothing,
        };
        self.compare(d, found).await
    }

    /// The requests of a check: the first checksum file that exists.
    async fn find(&self, dir: &Url, name: &str, force: bool) -> Result<Option<Found>, SumsOutcome> {
        let mut cands: Vec<(String, Url)> = candidate_names(name)
            .into_iter()
            .filter_map(|c| {
                let url = dir.join(&encode_segment(&c)).ok()?;
                Some((c, url))
            })
            .collect();
        if force {
            // Remembered misses go last (stable): the not yet asked get the requests.
            cands.sort_by_key(|(_, u)| self.misses.recent(u.as_str()));
        }
        let mut requests = 0;
        for (cand, url) in cands {
            if requests >= MAX_REQUESTS {
                break;
            }
            let key = url.as_str().to_string();
            if !force && self.misses.recent(&key) {
                continue;
            }
            requests += 1;
            match self.fetcher.get(&url, None, MAX_CHECKSUM_BYTES).await {
                Ok(Fetched::Body { bytes, .. }) => {
                    let text = String::from_utf8_lossy(&bytes);
                    let sidecar = cand.starts_with(&format!("{name}."));
                    let entries = parse_checksums(&text, sidecar);
                    if entries.is_empty() {
                        self.misses.add(&key);
                        continue;
                    }
                    self.misses.forget(&key);
                    let mine = entries
                        .into_iter()
                        .filter(|e| {
                            e.name
                                .as_deref()
                                .is_none_or(|n| n.strip_prefix("./").unwrap_or(n) == name)
                        })
                        .collect();
                    return Ok(Some(Found {
                        file: cand,
                        url,
                        mine,
                    }));
                }
                Ok(Fetched::NotModified) => {}
                Err(FetchError::NotFound) => self.misses.add(&key),
                Err(FetchError::Status(_) | FetchError::TooLarge) => {}
                Err(FetchError::Network(e)) => {
                    // The host is not answering: more requests would not help.
                    return if force {
                        Err(SumsOutcome::Failed(format!("could not fetch {cand}: {e}")))
                    } else {
                        Ok(None)
                    };
                }
            }
        }
        Ok(None)
    }

    async fn compare(&self, d: &Download<'_>, found: Found) -> SumsOutcome {
        let Found { file, url, mine } = found;
        let file = file.as_str();
        let source_url = url.to_string();
        // SHA-256 first: it may be known already. A SHA-512 always costs a re-read.
        if let Some(e) = mine.iter().find(|e| e.algo == Algo::Sha256) {
            let (sha256, _) = match d.digests().await {
                Ok(h) => h,
                Err(why) => return SumsOutcome::Failed(why),
            };
            return if e.hex == sha256 {
                SumsOutcome::Match {
                    algo: "sha256",
                    source_url,
                }
            } else {
                SumsOutcome::Mismatch(format!(
                    "the SHA-256 in {file} is {}, this file's is {}",
                    short(&e.hex),
                    short(&sha256)
                ))
            };
        }
        let Some(e) = mine.iter().find(|e| e.algo == Algo::Sha512) else {
            return SumsOutcome::Nothing;
        };
        let Some(src) = d.sha512 else {
            return SumsOutcome::Failed("could not read the file to compute its SHA-512".into());
        };
        match src.sha512().await {
            Ok(h) if h == e.hex => SumsOutcome::Match {
                algo: "sha512",
                source_url,
            },
            Ok(h) => SumsOutcome::Mismatch(format!(
                "the SHA-512 in {file} is {}, this file's is {}",
                short(&e.hex),
                short(&h)
            )),
            Err(why) => SumsOutcome::Failed(why),
        }
    }
}

/// Percent-encode one path segment.
fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The domain a checksum result is reported for.
pub(crate) fn domain_for(d: &Download<'_>) -> String {
    domain_of(d.requested_url).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const H256: &str = "9f2c41d3a5b6c7d8e9f00112233445566778899aabbccddeeff0011223344556";
    const H512: &str = "9f2c41d3a5b6c7d8e9f00112233445566778899aabbccddeeff0011223344556\
                        9f2c41d3a5b6c7d8e9f00112233445566778899aabbccddeeff0011223344556";

    fn names(v: &[Entry]) -> Vec<(Algo, Option<&str>)> {
        v.iter().map(|e| (e.algo, e.name.as_deref())).collect()
    }

    #[test]
    fn gnu_text_and_binary_lines() {
        let t = format!("{H256}  tool-1.tar.gz\n{H256} *tool-2.tar.gz\n# comment\n\nnot a line\n");
        let v = parse_checksums(&t, false);
        assert_eq!(
            names(&v),
            [
                (Algo::Sha256, Some("tool-1.tar.gz")),
                (Algo::Sha256, Some("tool-2.tar.gz"))
            ]
        );
    }

    #[test]
    fn bsd_lines_and_names_with_parentheses() {
        let t = format!(
            "SHA256 (a (1).bin) = {}\nSHA512 (b.bin) = {H512}\n",
            H256.to_uppercase()
        );
        let v = parse_checksums(&t, false);
        assert_eq!(
            names(&v),
            [
                (Algo::Sha256, Some("a (1).bin")),
                (Algo::Sha512, Some("b.bin"))
            ]
        );
        assert_eq!(v[0].hex, H256, "hex is compared in lower case");
        // A label that disagrees with the digest length is not a checksum line.
        assert!(parse_checksums(&format!("SHA512 (x) = {H256}\n"), false).is_empty());
    }

    #[test]
    fn a_bare_hash_counts_only_as_the_whole_of_a_sidecar_file() {
        let t = format!("{H256}\n");
        assert_eq!(names(&parse_checksums(&t, true)), [(Algo::Sha256, None)]);
        assert!(parse_checksums(&t, false).is_empty());
        let two = format!("{H256}\n{H256}\n");
        assert!(parse_checksums(&two, true).is_empty());
        assert_eq!(names(&parse_checksums(H512, true)), [(Algo::Sha512, None)]);
    }

    #[test]
    fn html_and_wrong_lengths_parse_as_nothing() {
        assert!(parse_checksums("<html><body>404 Not Found</body></html>", true).is_empty());
        assert!(parse_checksums(&format!("{}  x\n", &H256[..40]), false).is_empty());
        assert!(parse_checksums(&format!("{}zz  x\n", &H256[..62]), false).is_empty());
    }

    #[test]
    fn names_are_percent_decoded_and_dirs_found() {
        let u = Url::parse("https://example.org/pub/a%20b.tgz?x=1#f").expect("url");
        assert_eq!(name_of(&u).as_deref(), Some("a b.tgz"));
        let (dir, name) = directory_and_name(&u).expect("dir");
        assert_eq!(
            (dir.as_str(), name.as_str()),
            ("https://example.org/pub/", "a b.tgz")
        );
        assert_eq!(
            name_of(&Url::parse("https://example.org/pub/").expect("u")),
            None
        );
        let u = Url::parse("https://u:p@example.org:8443/f").expect("url");
        let (dir, _) = directory_and_name(&u).expect("dir");
        assert_eq!(dir.as_str(), "https://example.org:8443/");
    }

    #[test]
    fn candidates_are_in_the_documented_order() {
        assert_eq!(
            candidate_names("f"),
            [
                "f.sha256",
                "f.sha256sum",
                "f.sha512",
                "SHA256SUMS",
                "SHA512SUMS",
                "sha256sums.txt"
            ]
        );
    }
}
