//! NDM's own copy of `yt-dlp`, fetched and kept up to date from the project's releases.
//!
//! The site it is for changes so often that a copy some months old is turned away, and
//! what a system brings is mostly older than that. But a program that is fetched and run
//! has to be the right one. What counts is the signature alone, not where a file came from:
//!
//! 1. the signature of the release's list of checksums, under the key built in here
//!    ([`KEY`]), which is never fetched;
//! 2. the time of that signature, which is part of what is signed: the list does not say
//!    which version it is for, so an old one could be passed off as new. Nothing older
//!    than the copy that is there, or than [`FLOOR`], is taken;
//! 3. the program's SHA-256, under its exact name in that list;
//! 4. it starts, and says it is the version it was offered as.
//!
//! Only then is it put in place, by the rename of a folder that also holds the list and
//! its signature. 1 and 3 are checked again before each use. Nothing is fetched before
//! somebody asks for a YouTube video, and then about once a day.
//!
//! When the project changes its key, updates stop until NDM brings the new one.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA512, RsaPublicKeyComponents};
use reqwest::{Client, redirect};
use sha2::{Digest as _, Sha256};

/// "Simon Sawicki (yt-dlp signing key)", RSA 4096, OpenPGP fingerprint
/// AC0CBBE6848D6A873464AF4E57CF65933B5A7581; the same on keys.openpgp.org.
const KEY: &str = "f4ac5f738c63c0b74b6196de42d5e6f371c0155fb35bd6ff9ea908e4f96119753113542837580339\
     9e002b947766fdf66acd480efa9018ac1eb418a7a0edf7d40dff92d1714a11975e44b61e01aaaa2a\
     14a26d56a50e3bce04ecedbb75bad3b1cb113400a80ef04cfb88b765aa9a92fad0d21ccabdbb2f1a\
     a681d37798dbd9da22cef9b3f49ca47f0be3e013d1f8cadcb00dad76cccc7a3e66429d538e3aee97\
     644166754c71750f5f143a9df4b701298d8b0ce712628d6c698d185a26561edcd5a19bb590ece39d\
     2e458eaff204724b2260c7ee93711e6eecfcf9dababa66405b4316bba4b7eda58439e9294986aff2\
     3fdc81ea1ff5fef673e84b8ba2a90e47a5b941f012bee167e96a2120ef92e7bee38f7d920f298c97\
     6bfd00ed0a2333080eac3f3ca334fe54290a92427e8a35d9ee01cd8e670169474a2bb7c320439823\
     adcbc9ce905a41904e28057df4945d61c308ef5a5cd84fdde8ea15680632d094b2b6e4709916b966\
     3bab9011cbfd391db48cdcae0353d7aab67c66895d5643c9d7b88f49809411be1e4f4e49f2e4bb71\
     ab3726aaf58ef538c705baecd7804f10ef5f717c4a2ff08505bcd70d2bef02002b76aaa53289dc43\
     fca271395f2faab327c10a162a96d7840c4dd027e92bae653a1d5c24e2227c284fb5a38ee14f28a7\
     6f7c7d463f86e7a9dcd39f32f10920c812d7f27cfb085fef4623b26493fcd98d";
const EXPONENT: [u8; 3] = [1, 0, 1];
/// When 2026.12.12 was signed: older releases are not taken, also not as the first one.
const FLOOR: u64 = 1_797_120_954;
const SOURCE: &str = "https://github.com/yt-dlp/yt-dlp/releases";
const SUMS: &str = "SHA2-256SUMS";
const SIG: &str = "SHA2-256SUMS.sig";
/// Holds the time of the last look for a new version.
const CHECKED: &str = "checked";
/// Holds which version (the time of its signature) did not run here, and when that was.
const UNFIT: &str = "unfit";
/// What folders that are not finished start with.
const UNFINISHED: &str = ".new-";

const CHECK_EVERY: Duration = Duration::from_secs(24 * 3600);
/// After a look that failed, or before one because the site refused.
const TRY_AGAIN: Duration = Duration::from_secs(10 * 60);
/// For the list and its signature.
const MAX_TEXT: u64 = 64 << 10;
const MAX_PROGRAM: u64 = 200 << 20;
const START_TIME: Duration = Duration::from_secs(60);

/// The build for this computer that needs nothing else, by its name in a release.
fn asset() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "yt-dlp_linux",
        ("linux", "aarch64") => "yt-dlp_linux_aarch64",
        ("macos", _) => "yt-dlp_macos",
        ("windows", "x86_64") => "yt-dlp.exe",
        ("windows", "aarch64") => "yt-dlp_arm64.exe",
        _ => return None,
    })
}

/// Where releases come from and who signs them.
struct Origin {
    base: String,
    modulus: Vec<u8>,
    floor: u64,
    /// Only `https`, and only GitHub's own hosts.
    strict: bool,
}

/// Keeps the copy.
pub(crate) struct Keeper {
    dir: PathBuf,
    origin: Origin,
    client: Client,
    on: AtomicBool,
    /// One update at a time.
    updating: tokio::sync::Mutex<()>,
    tried: Mutex<Option<Instant>>,
}

struct Copy {
    program: PathBuf,
    signed: u64,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Takes `n` bytes off the front.
fn take<'a>(from: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, rest) = from.split_at_checked(n)?;
    *from = rest;
    Some(head)
}

fn number(from: &mut &[u8], bytes: usize) -> Option<usize> {
    let raw = take(from, bytes)?;
    Some(raw.iter().fold(0, |n, b| (n << 8) | usize::from(*b)))
}

/// Check a detached OpenPGP signature of `message` and say when it was made (Unix
/// seconds). Knows the one form that is in use: a single version 4 signature of a
/// document, RSA with SHA-512. Anything else is no signature.
fn verify(message: &[u8], sig: &[u8], modulus: &[u8]) -> Option<u64> {
    let mut rest = sig;
    // The packet's head: a signature, in the old form with a length of two bytes.
    if number(&mut rest, 1)? != 0x89 {
        return None;
    }
    let len = number(&mut rest, 2)?;
    let packet = take(&mut rest, len)?;
    if !rest.is_empty() {
        return None;
    }
    let mut rest = packet;
    // Version 4, of a document, RSA, SHA-512.
    if take(&mut rest, 4)? != [4, 0, 1, 10] {
        return None;
    }
    let len = number(&mut rest, 2)?;
    let mut hashed = take(&mut rest, len)?;
    let signed_part = packet.get(..6 + len)?;
    let mut made = None;
    while !hashed.is_empty() {
        let len = match number(&mut hashed, 1)? {
            n @ 0..192 => n,
            _ => return None,
        };
        let mut sub = take(&mut hashed, len)?;
        match number(&mut sub, 1)? {
            2 if made.is_none() && sub.len() == 4 => made = number(&mut sub, 4),
            2 => return None,
            // Marked as one that has to be understood.
            critical if critical & 0x80 != 0 => return None,
            _ => {}
        }
    }
    let len = number(&mut rest, 2)?;
    take(&mut rest, len)?; // not signed, not used
    take(&mut rest, 2)?; // the start of the digest: the signature says it all
    let bits = number(&mut rest, 2)?;
    let value = take(&mut rest, bits.div_ceil(8))?;
    if !rest.is_empty() || value.len() > modulus.len() {
        return None;
    }
    // Leading zeros are left out of the packet.
    let mut padded = vec![0; modulus.len() - value.len()];
    padded.extend_from_slice(value);

    let mut whole = message.to_vec();
    whole.extend_from_slice(signed_part);
    whole.extend_from_slice(&[4, 0xff]);
    whole.extend_from_slice(&u32::try_from(signed_part.len()).ok()?.to_be_bytes());
    let key = RsaPublicKeyComponents {
        n: modulus,
        e: &EXPONENT[..],
    };
    key.verify(&RSA_PKCS1_2048_8192_SHA512, &whole, &padded)
        .ok()?;
    u64::try_from(made?).ok()
}

/// The checksum of the file with exactly this name.
fn sum_of(sums: &[u8], name: &str) -> Option<[u8; 32]> {
    let text = std::str::from_utf8(sums).ok()?;
    let mut found = text
        .lines()
        .filter_map(|l| l.split_once("  "))
        .filter(|(_, n)| *n == name);
    let (sum, _) = found.next()?;
    if found.next().is_some() {
        return None;
    }
    hex::decode(sum).ok()?.try_into().ok()
}

fn sha256_of(file: &Path) -> std::io::Result<[u8; 32]> {
    let mut file = std::fs::File::open(file)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        match file.read(&mut buf)? {
            0 => return Ok(hasher.finalize().into()),
            n => hasher.update(&buf[..n]),
        }
    }
}

fn write_through(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = std::fs::File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

impl Keeper {
    pub(crate) fn new(dir: PathBuf, no_proxy: bool, agent: &str) -> Result<Self, reqwest::Error> {
        let origin = Origin {
            base: SOURCE.into(),
            modulus: hex::decode(KEY).unwrap_or_default(),
            floor: FLOOR,
            strict: true,
        };
        Self::with_origin(dir, origin, no_proxy, agent)
    }

    fn with_origin(
        dir: PathBuf,
        origin: Origin,
        no_proxy: bool,
        agent: &str,
    ) -> Result<Self, reqwest::Error> {
        let strict = origin.strict;
        let follow = redirect::Policy::custom(move |a| {
            let host = a.url().host_str().unwrap_or_default();
            let known = host == "github.com" || host.ends_with(".githubusercontent.com");
            if a.previous().len() > 5 || (strict && !known) {
                a.error("led away from GitHub")
            } else {
                a.follow()
            }
        });
        let mut b = Client::builder()
            .redirect(follow)
            .https_only(strict)
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30))
            .user_agent(agent);
        if no_proxy {
            b = b.no_proxy();
        }
        let me = Self {
            dir,
            origin,
            client: b.build()?,
            on: AtomicBool::new(true),
            updating: tokio::sync::Mutex::default(),
            tried: Mutex::default(),
        };
        // NDM was killed while it ran one: nobody else uses this folder.
        me.sweep(crate::engine::YT_DLP_RUNNING);
        Ok(me)
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Fetch and update, or only use what is there.
    pub(crate) fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }

    pub(crate) fn is_on(&self) -> bool {
        self.on.load(Ordering::Relaxed) && asset().is_some()
    }

    /// The folders of finished copies, the newest first. They are named after the time
    /// of the signature, which is only a hint here: [`Self::check_copy`] looks at it.
    fn folders(&self) -> Vec<PathBuf> {
        let mut all: Vec<(u64, PathBuf)> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Some((e.file_name().to_str()?.parse().ok()?, e.path())))
            .collect();
        all.sort_by_key(|(signed, _)| std::cmp::Reverse(*signed));
        all.into_iter().map(|(_, p)| p).collect()
    }

    fn check_copy(&self, folder: &Path) -> Option<Copy> {
        let name = asset()?;
        let sums = std::fs::read(folder.join(SUMS)).ok()?;
        let sig = std::fs::read(folder.join(SIG)).ok()?;
        let signed = verify(&sums, &sig, &self.origin.modulus)?;
        let program = folder.join(name);
        (signed >= self.origin.floor && sha256_of(&program).ok()? == sum_of(&sums, name)?)
            .then_some(Copy { program, signed })
    }

    fn newest(&self) -> Option<Copy> {
        self.folders().iter().find_map(|f| {
            let copy = self.check_copy(f);
            if copy.is_none() {
                tracing::warn!("{} is not what was signed; not used", f.display());
            }
            copy
        })
    }

    /// The copy that is there, checked.
    pub(crate) async fn installed(self: &Arc<Self>) -> Option<PathBuf> {
        let me = Arc::clone(self);
        let copy = tokio::task::spawn_blocking(move || me.newest()).await;
        copy.ok().flatten().map(|c| c.program)
    }

    /// Is it time to look for a new version?
    pub(crate) fn due(&self) -> bool {
        let last = std::fs::read_to_string(self.dir.join(CHECKED))
            .ok()
            .and_then(|t| t.trim().parse::<u64>().ok());
        let now = unix_now();
        // A time to come is a clock that was wrong.
        last.is_none_or(|t| t > now || now - t >= CHECK_EVERY.as_secs()) && !self.just_tried()
    }

    pub(crate) fn just_tried(&self) -> bool {
        let tried = self.tried.lock().unwrap_or_else(PoisonError::into_inner);
        tried.is_some_and(|t| t.elapsed() < TRY_AGAIN)
    }

    /// Look for a new version and put it in place. Goes on when the caller does not wait.
    pub(crate) fn update(self: &Arc<Self>) -> tokio::task::JoinHandle<Result<PathBuf, String>> {
        let me = Arc::clone(self);
        tokio::spawn(async move {
            let asked = Instant::now();
            let _one = me.updating.lock().await;
            // Another caller has done it meanwhile.
            let done = *me.tried.lock().unwrap_or_else(PoisonError::into_inner);
            if done.is_some_and(|t| t >= asked)
                && let Some(p) = me.installed().await
            {
                return Ok(p);
            }
            let result = me.fetch().await;
            *me.tried.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
            match &result {
                Ok(p) => tracing::info!("yt-dlp is up to date: {}", p.display()),
                Err(e) => tracing::warn!("yt-dlp was not updated: {e}"),
            }
            result
        })
    }

    async fn get(&self, url: &str) -> Result<reqwest::Response, String> {
        let r = self.client.get(url).send().await;
        r.and_then(reqwest::Response::error_for_status)
            .map_err(|e| {
                let e = e.without_url();
                format!("yt-dlp, which YouTube videos need, cannot be fetched from GitHub: {e}")
            })
    }

    async fn small(&self, url: &str) -> Result<Vec<u8>, String> {
        let mut r = self.get(url).await?;
        let mut all = Vec::new();
        while let Some(c) = r.chunk().await.map_err(|e| e.without_url().to_string())? {
            if (all.len() + c.len()) as u64 > MAX_TEXT {
                return Err("yt-dlp's list of checksums is too long".into());
            }
            all.extend_from_slice(&c);
        }
        Ok(all)
    }

    async fn fetch(self: &Arc<Self>) -> Result<PathBuf, String> {
        let name = asset().ok_or("there is no yt-dlp for this computer")?;
        let base = &self.origin.base;
        let page = self.get(&format!("{base}/latest")).await?;
        let version = page
            .url()
            .path()
            .rsplit_once("/tag/")
            .map(|(_, v)| v.to_owned())
            .filter(|v| {
                !v.is_empty() && v.len() < 32 && v.chars().all(|c| c.is_ascii_digit() || c == '.')
            })
            .ok_or("yt-dlp's newest version is not known")?;
        let of = |file: &str| format!("{base}/download/{version}/{file}");
        let sums = self.small(&of(SUMS)).await?;
        let sig = self.small(&of(SIG)).await?;
        let signed = verify(&sums, &sig, &self.origin.modulus)
            .ok_or("the signature of the new yt-dlp is not right; it was not taken")?;
        let me = Arc::clone(self);
        let have = tokio::task::spawn_blocking(move || me.newest())
            .await
            .map_err(|e| e.to_string())?;
        if signed < self.origin.floor || have.as_ref().is_some_and(|c| signed < c.signed) {
            return Err("an old yt-dlp was offered as the newest; it was not taken".into());
        }
        if let Some(c) = have.filter(|c| c.signed == signed) {
            self.note_check();
            return Ok(c.program);
        }
        let sum = sum_of(&sums, name).ok_or("the new yt-dlp has no build for this computer")?;
        if self.is_unfit(signed) {
            return Err(format!("yt-dlp {version} does not run on this computer"));
        }

        let io = |e: std::io::Error| format!("cannot save yt-dlp: {e}");
        private_dir(&self.dir).map_err(io)?;
        self.sweep(UNFINISHED);
        // Gone again if anything below fails.
        let new = tempfile::Builder::new()
            .prefix(UNFINISHED)
            .tempdir_in(&self.dir)
            .map_err(io)?;
        let program = new.path().join(name);
        self.program(&of(name), &program, sum).await?;
        write_through(&new.path().join(SUMS), &sums).map_err(io)?;
        write_through(&new.path().join(SIG), &sig).map_err(io)?;
        let says = version_of(&program, Some(new.path())).await;
        if says.as_ref() != Ok(&version) {
            let _ = std::fs::write(self.dir.join(UNFIT), format!("{signed} {}", unix_now()));
            let says = says?;
            return Err(format!(
                "yt-dlp {version} says it is {says}; it was not taken"
            ));
        }
        let place = self.dir.join(signed.to_string());
        // Only there when it is not what was signed, or else it would have been found.
        let _ = std::fs::remove_dir_all(&place);
        // Windows may still be looking through a program that has just run.
        let mut tries = 0;
        while let Err(e) = std::fs::rename(new.path(), &place) {
            tries += 1;
            if tries > 20 {
                return Err(io(e));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let _ = new.keep();
        self.note_check();
        // The last but one stays, for downloads that use it now.
        for old in self.folders().iter().skip(2) {
            let _ = std::fs::remove_dir_all(old);
        }
        Ok(place.join(name))
    }

    async fn program(&self, url: &str, to: &Path, sum: [u8; 32]) -> Result<(), String> {
        let io = |e: std::io::Error| format!("cannot save yt-dlp: {e}");
        let mut r = self.get(url).await?;
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            open.mode(0o700);
        }
        let mut file = open.open(to).map_err(io)?;
        let (mut hasher, mut len) = (Sha256::new(), 0);
        while let Some(c) = r
            .chunk()
            .await
            .map_err(|e| format!("yt-dlp came cut short: {}", e.without_url()))?
        {
            len += c.len() as u64;
            if len > MAX_PROGRAM {
                return Err("the new yt-dlp is too large; it was not taken".into());
            }
            hasher.update(&c);
            file.write_all(&c).map_err(io)?;
        }
        file.sync_all().map_err(io)?;
        if <[u8; 32]>::from(hasher.finalize()) != sum {
            return Err("the new yt-dlp is not what was signed; it was not taken".into());
        }
        Ok(())
    }

    /// Did this version not run here, less than a day ago? It is large: not fetched again
    /// for each video.
    fn is_unfit(&self, signed: u64) -> bool {
        let noted = std::fs::read_to_string(self.dir.join(UNFIT)).unwrap_or_default();
        let mut numbers = noted.split(' ').map(|n| n.trim().parse::<u64>().ok());
        let (which, when) = (numbers.next().flatten(), numbers.next().flatten());
        let now = unix_now();
        which == Some(signed) && when.is_some_and(|w| w <= now && now - w < CHECK_EVERY.as_secs())
    }

    fn note_check(&self) {
        let _ = std::fs::write(self.dir.join(CHECKED), unix_now().to_string());
    }

    /// Take away what was cut off: folders that start with `prefix`.
    fn sweep(&self, prefix: &str) {
        for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with(prefix) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}

/// The version `program` says it is.
pub(crate) async fn version_of(program: &Path, temp: Option<&Path>) -> Result<String, String> {
    let ask = async {
        for _ in 0..20 {
            let mut c = crate::engine::yt_dlp_command(program, temp);
            c.args(["--ignore-config", "--version"]);
            match tokio::process::Command::from(c)
                .kill_on_drop(true)
                .output()
                .await
            {
                // Another thread was starting a program while this one was written.
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                other => return other,
            }
        }
        Err(std::io::ErrorKind::ExecutableFileBusy.into())
    };
    match tokio::time::timeout(START_TIME, ask).await {
        Ok(Ok(out)) if out.status.success() => {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        }
        Ok(Err(e)) => Err(format!("yt-dlp does not start: {e}")),
        _ => Err("yt-dlp does not start".into()),
    }
}

/// Is a version such as `2026.12.12` from the last three months?
pub(crate) fn is_recent(version: &str) -> bool {
    days_of(version).is_some_and(|d| unix_now() / 86_400 <= d + 90)
}

/// Days since 1970 (Howard Hinnant's `days_from_civil`).
fn days_of(version: &str) -> Option<u64> {
    let mut parts = version.split('.').map(|p| p.parse::<u64>().ok());
    let (y, m, d) = (parts.next()??, parts.next()??, parts.next()??);
    if !(2000..3000).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y = if m <= 2 { y - 1 } else { y };
    let day = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    Some(y / 400 * 146_097 + (y % 400) * 365 + (y % 400) / 4 - (y % 400) / 100 + day - 719_468)
}

/// A stand-in for the project's releases, with a key of its own.
#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
pub(crate) mod testing {
    use std::collections::HashMap;

    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::rsa::{KeyPair, KeySize};
    use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_SHA512};
    use axum::extract::State;
    use axum::http::{StatusCode, Uri, header};
    use axum::response::{IntoResponse as _, Response};

    use super::*;

    type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;

    pub(crate) struct Releases {
        pub(crate) key: KeyPair,
        pub(crate) base: String,
        files: Files,
        asked: Arc<Mutex<Vec<String>>>,
    }

    async fn serve(
        State((files, asked)): State<(Files, Arc<Mutex<Vec<String>>>)>,
        uri: Uri,
    ) -> Response {
        let path = uri.path().to_owned();
        asked.lock().unwrap().push(path.clone());
        let files = files.lock().unwrap();
        if path == "/latest" {
            let Some(v) = files.get("latest") else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let to = format!("/tag/{}", String::from_utf8_lossy(v));
            return (StatusCode::FOUND, [(header::LOCATION, to)]).into_response();
        }
        match files.get(&path) {
            Some(b) => b.clone().into_response(),
            None if path.starts_with("/tag/") => "page".into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        }
    }

    /// An OpenPGP signature such as `gpg --detach-sign` makes.
    pub(crate) fn sign(key: &KeyPair, message: &[u8], made: u32) -> Vec<u8> {
        let mut signed = vec![4, 0, 1, 10, 0, 6, 5, 2];
        signed.extend(made.to_be_bytes());
        let mut whole = message.to_vec();
        whole.extend(&signed);
        whole.extend([4, 0xff, 0, 0, 0, u8::try_from(signed.len()).unwrap()]);
        let mut value = vec![0; key.public_modulus_len()];
        key.sign(&RSA_PKCS1_SHA512, &SystemRandom::new(), &whole, &mut value)
            .unwrap();
        // A number of OpenPGP has no zeros in front, and says its length in bits.
        let zeros = value.iter().take_while(|b| **b == 0).count();
        let value = &value[zeros..];
        let bits = value.len() * 8 - value[0].leading_zeros() as usize;
        let mut packet = signed;
        packet.extend([0, 0, 0, 0]);
        packet.extend(u16::try_from(bits).unwrap().to_be_bytes());
        packet.extend(value);
        let mut out = vec![0x89];
        out.extend(u16::try_from(packet.len()).unwrap().to_be_bytes());
        out.extend(packet);
        out
    }

    impl Releases {
        pub(crate) async fn start() -> Self {
            let (files, asked) = (Files::default(), Arc::default());
            let app = axum::Router::new()
                .fallback(serve)
                .with_state((Arc::clone(&files), Arc::clone(&asked)));
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", l.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(l, app).await });
            Self {
                key: KeyPair::generate(KeySize::Rsa2048).unwrap(),
                base,
                files,
                asked,
            }
        }

        pub(crate) fn put(&self, path: &str, bytes: impl Into<Vec<u8>>) {
            let mut files = self.files.lock().unwrap();
            files.insert(path.to_owned(), bytes.into());
        }

        /// What was asked for since the last time.
        pub(crate) fn asked(&self) -> Vec<String> {
            std::mem::take(&mut *self.asked.lock().unwrap())
        }

        /// Offer `script` as the newest version.
        pub(crate) fn release(&self, version: &str, made: u32, script: &str) {
            let name = asset().unwrap();
            let program = format!(
                "#!/bin/sh\ncase \"$*\" in *--version*) echo {version}; exit;; esac\n{script}\n"
            );
            let sums = format!(
                "{}  {name}.zip\n{}  {name}\n",
                hex::encode([7; 32]),
                hex::encode(Sha256::digest(&program))
            );
            self.put("latest", version);
            let at = |f: &str| format!("/download/{version}/{f}");
            self.put(&at(SIG), sign(&self.key, sums.as_bytes(), made));
            self.put(&at(SUMS), sums);
            self.put(&at(name), program);
        }

        pub(crate) fn keeper(&self, dir: &Path) -> Arc<Keeper> {
            let origin = Origin {
                base: self.base.clone(),
                modulus: self
                    .key
                    .public_key()
                    .modulus()
                    .big_endian_without_leading_zero()
                    .to_vec(),
                floor: 1000,
                strict: false,
            };
            Arc::new(Keeper::with_origin(dir.join("yt-dlp"), origin, true, "test").unwrap())
        }
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::testing::{Releases, sign};
    use super::*;

    const REAL_SUMS: &[u8] = include_bytes!("testdata/SHA2-256SUMS");
    const REAL_SIG: &[u8] = include_bytes!("testdata/SHA2-256SUMS.sig");

    async fn update(k: &Arc<Keeper>) -> Result<PathBuf, String> {
        k.update().await.unwrap()
    }

    fn left(k: &Keeper) -> Vec<String> {
        let mut all: Vec<_> = std::fs::read_dir(k.dir())
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        all.sort();
        all
    }

    #[test]
    fn a_real_release_is_right_and_no_byte_of_it_may_change() {
        let key = hex::decode(KEY).unwrap();
        assert_eq!(key.len(), 512);
        assert_eq!(verify(REAL_SUMS, REAL_SIG, &key), Some(FLOOR));
        for name in [
            "yt-dlp_linux",
            "yt-dlp_linux_aarch64",
            "yt-dlp_macos",
            "yt-dlp.exe",
            "yt-dlp_arm64.exe",
        ] {
            assert!(sum_of(REAL_SUMS, name).is_some(), "{name}");
        }
        for i in (0..REAL_SUMS.len()).step_by(7) {
            let mut bad = REAL_SUMS.to_vec();
            bad[i] ^= 1;
            assert_eq!(verify(&bad, REAL_SIG, &key), None, "list, byte {i}");
        }
        // Not signed: the second list of subpackets (its content), and the start of the
        // digest. Nothing of them is used.
        let hashed_end = 3 + 6 + usize::from(REAL_SIG[8]);
        let free = hashed_end + 2..hashed_end + 2 + usize::from(REAL_SIG[hashed_end + 1]) + 2;
        for i in 0..REAL_SIG.len() {
            let mut bad = REAL_SIG.to_vec();
            bad[i] ^= 1;
            let same_length_in_bits = i == free.end || i == free.end + 1;
            if !free.contains(&i) && !same_length_in_bits {
                assert_eq!(verify(REAL_SUMS, &bad, &key), None, "signature, byte {i}");
            }
        }
        for n in 0..REAL_SIG.len() {
            assert_eq!(verify(REAL_SUMS, &REAL_SIG[..n], &key), None);
        }
        let more = [REAL_SIG, &[0]].concat();
        assert_eq!(verify(REAL_SUMS, &more, &key), None);
        let twice = [REAL_SIG, REAL_SIG].concat();
        assert_eq!(verify(REAL_SUMS, &twice, &key), None);
    }

    #[test]
    fn only_the_exact_name_counts() {
        let a = "a".repeat(64);
        let list = format!("{a}  yt-dlp_linux.zip\n{a}  x/yt-dlp_linux\n{a}  yt-dlp\n");
        assert_eq!(sum_of(list.as_bytes(), "yt-dlp_linux"), None);
        assert_eq!(sum_of(list.as_bytes(), "yt-dlp"), Some([0xaa; 32]));
        let twice = format!("{list}{a}  yt-dlp\n");
        assert_eq!(sum_of(twice.as_bytes(), "yt-dlp"), None);
        assert_eq!(sum_of(b"aa  yt-dlp\n", "yt-dlp"), None);
    }

    #[tokio::test]
    async fn a_signature_that_starts_with_zeros_is_right_too() {
        let r = Releases::start().await;
        let k = r.keeper(Path::new("/nowhere"));
        let full = sign(&r.key, b"0", 2000).len();
        let short = (0..5000_u32).find_map(|n| {
            let m = n.to_string();
            let s = sign(&r.key, m.as_bytes(), 2000);
            (s.len() < full).then_some((m, s))
        });
        let (m, s) = short.expect("one in 256");
        assert_eq!(verify(m.as_bytes(), &s, &k.origin.modulus), Some(2000));
        assert_eq!(verify(b"else", &s, &k.origin.modulus), None);
    }

    #[tokio::test]
    async fn it_is_fetched_updated_and_checked_before_each_use() {
        use std::os::unix::fs::PermissionsExt as _;
        let d = tempfile::tempdir().unwrap();
        let r = Releases::start().await;
        let k = r.keeper(d.path());
        assert!(k.installed().await.is_none() && k.due());
        r.release("2026.01.01", 2000, "");
        let first = update(&k).await.unwrap();
        assert_eq!(k.installed().await.as_ref(), Some(&first));
        assert!(!k.due());
        assert_eq!(left(&k), ["2000", CHECKED]);
        let mode = std::fs::metadata(k.dir()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);

        // Nothing new: the program is not fetched again.
        r.asked();
        assert_eq!(update(&k).await.unwrap(), first);
        assert_eq!(r.asked().len(), 4, "latest, its page, list, signature");

        r.release("2026.02.02", 3000, "");
        let second = update(&k).await.unwrap();
        r.release("2026.03.03", 4000, "");
        let third = update(&k).await.unwrap();
        assert_eq!(
            left(&k),
            ["3000", "4000", CHECKED],
            "the last but one stays"
        );

        // Changed on the disk: the one before is used, and the next look mends it.
        std::fs::write(&third, "#!/bin/sh\necho evil\n").unwrap();
        assert_eq!(k.installed().await, Some(second));
        assert_eq!(update(&k).await.unwrap(), third);
        assert_eq!(k.installed().await, Some(third));

        // A day later, or with a clock that was wrong.
        *k.tried.lock().unwrap() = None;
        assert!(!k.due());
        for t in [unix_now() - 25 * 3600, unix_now() + 9999] {
            std::fs::write(k.dir().join(CHECKED), t.to_string()).unwrap();
            assert!(k.due());
        }
    }

    #[tokio::test]
    async fn what_is_not_right_is_not_taken_and_the_old_one_stays() {
        let d = tempfile::tempdir().unwrap();
        let r = Releases::start().await;
        let k = r.keeper(d.path());
        r.release("2026.01.01", 2000, "");
        let good = update(&k).await.unwrap();
        let name = asset().unwrap();
        let v = "2026.02.02";
        let at = |f: &str| format!("/download/{v}/{f}");
        let new = || r.release(v, 3000, "");
        let mut wrong: Vec<(&str, String)> = Vec::new();

        new();
        r.put(&at(name), "#!/bin/sh\necho 2026.02.02 # evil\n");
        wrong.push(("not what was signed", update(&k).await.unwrap_err()));

        new();
        r.put(&at(SUMS), format!("{}  {name}\n", hex::encode([1; 32])));
        wrong.push(("signature", update(&k).await.unwrap_err()));

        new();
        let other = Releases::start().await;
        let list = format!("{}  {name}\n", hex::encode([1; 32]));
        r.put(&at(SIG), sign(&other.key, list.as_bytes(), 3000));
        r.put(&at(SUMS), list);
        wrong.push(("signature", update(&k).await.unwrap_err()));

        // Rightly signed, but an older one, under a new name.
        r.release(v, 1500, "");
        wrong.push(("old yt-dlp", update(&k).await.unwrap_err()));

        // Rightly signed, but it is not the version it is offered as. (Or does not start.)
        let script = "#!/bin/sh\necho 2025.01.01\n";
        let list = format!("{}  {name}\n", hex::encode(Sha256::digest(script)));
        r.put(&at(SIG), sign(&r.key, list.as_bytes(), 3000));
        r.put(&at(SUMS), list);
        r.put(&at(name), script);
        wrong.push(("says it is", update(&k).await.unwrap_err()));

        std::fs::remove_file(k.dir().join(UNFIT)).unwrap();
        let script = "#!/bin/sh\nexit 1\n";
        let list = format!("{}  {name}\n", hex::encode(Sha256::digest(script)));
        r.put(&at(SIG), sign(&r.key, list.as_bytes(), 3000));
        r.put(&at(SUMS), list);
        r.put(&at(name), script);
        wrong.push(("does not start", update(&k).await.unwrap_err()));

        // Not fetched again for the next video, but again a day later, or when it is another.
        r.asked();
        let again = update(&k).await.unwrap_err();
        assert!(again.contains("does not run"), "{again}");
        assert!(!r.asked().contains(&at(name)));
        let day_ago = unix_now() - CHECK_EVERY.as_secs();
        std::fs::write(k.dir().join(UNFIT), format!("3000 {day_ago}")).unwrap();
        update(&k).await.unwrap_err();
        assert!(r.asked().contains(&at(name)));
        std::fs::remove_file(k.dir().join(UNFIT)).unwrap();

        new();
        r.put(&at(SUMS), vec![b'a'; 100_000]);
        wrong.push(("too long", update(&k).await.unwrap_err()));

        r.put("latest", "evil");
        wrong.push(("not known", update(&k).await.unwrap_err()));

        for (part, why) in &wrong {
            assert!(why.contains(part), "{part}: {why}");
        }
        assert_eq!(k.installed().await, Some(good));
        assert_eq!(left(&k), ["2000", CHECKED], "nothing else stays");
    }

    #[tokio::test]
    async fn the_first_one_may_not_be_an_old_one_either() {
        let d = tempfile::tempdir().unwrap();
        let r = Releases::start().await;
        let k = r.keeper(d.path());
        r.release("2026.01.01", 999, "");
        assert!(update(&k).await.unwrap_err().contains("old yt-dlp"));
        assert!(k.installed().await.is_none());
    }

    #[tokio::test]
    async fn a_download_that_is_cut_short_leaves_nothing() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let d = tempfile::tempdir().unwrap();
        let r = Releases::start().await;
        let k = r.keeper(d.path());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/x", l.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let _ = s.read(&mut [0; 1024]).await;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 99\r\n\r\nhalf")
                .await;
        });
        let to = d.path().join("x");
        let why = k.program(&url, &to, [0; 32]).await.unwrap_err();
        assert!(why.contains("cut short"), "{why}");

        // What a killed NDM has left goes away.
        std::fs::create_dir_all(k.dir().join(".new-1")).unwrap();
        std::fs::create_dir_all(k.dir().join(".run-1/_MEI1")).unwrap();
        let k = r.keeper(d.path());
        r.release("2026.01.01", 2000, "");
        update(&k).await.unwrap();
        assert_eq!(left(&k), ["2000", CHECKED]);
    }

    #[tokio::test]
    async fn the_real_source_is_never_left() {
        let d = tempfile::tempdir().unwrap();
        let k = Keeper::new(d.path().into(), true, "test").unwrap();
        assert!(k.get("http://github.com/").await.is_err(), "not https");
        let r = Releases::start().await;
        r.put("latest", "1");
        assert!(k.get(&format!("{}/latest", r.base)).await.is_err());
    }

    #[test]
    fn versions_are_dates() {
        assert_eq!(days_of("1970.1.1"), None);
        assert_eq!(days_of("2000.03.01"), Some(11_017));
        assert_eq!(days_of("2026.12.12"), Some(FLOOR / 86_400 - 1));
        assert!(!is_recent("2020.01.01") && !is_recent("stable") && is_recent("2999.01.01"));
    }
}
